#![allow(clippy::disallowed_methods)] // TODO: migrate remaining Mutex::lock call sites to vibeface_protocol::lock

use crate::platform::ipc::Stream as LocalStream;
use crate::transport;
use crate::{
    failure::{self, ExecFailure, FailureKind},
    methods::{self, Category},
    turn::{TurnStatus, turn_snapshot},
};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    fmt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{RwLock, mpsc, oneshot, watch},
    time::{Instant, timeout},
};
#[cfg(test)]
use tokio_tungstenite::client_async;
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use vibeface_protocol::{RpcId, now_ms};

const RPC_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub struct CodexError {
    pub uncertain: bool,
    /// The App Server itself answered with this error, as for a thread it does not know; a lost
    /// connection or timeout is not an answer.
    pub answered: bool,
    pub message: String,
}

impl fmt::Display for CodexError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CodexError {}

impl CodexError {
    /// Why it failed: Codex's answer by its wording, else a refusal; no answer is a transport
    /// failure.
    pub fn failure(&self) -> ExecFailure {
        let otherwise = if self.answered {
            FailureKind::Rejected
        } else {
            FailureKind::Transport
        };
        ExecFailure::upstream(self.message.clone(), otherwise)
    }

    /// The App Server itself answered `thread/read` that it has no such thread: neither its
    /// Codex folder nor its memory holds one with this ID, as for a session of another Codex
    /// folder. Resuming or retrying cannot load it; a lost connection or another refusal says
    /// nothing about it. Read only a `thread/read` answer this way: turn methods say "thread not
    /// found" for a thread that is saved but not loaded.
    pub fn missing_thread(&self) -> bool {
        if !self.answered {
            return false;
        }
        match self.message.strip_prefix(REJECTED) {
            Some(body) => serde_json::from_str::<Value>(body)
                .is_ok_and(|body| body["message"].as_str().is_some_and(failure::no_thread)),
            None => failure::no_thread(&self.message),
        }
    }
}

/// Leads the JSON-RPC error object the App Server answered a request with.
const REJECTED: &str = "Codex rejected request: ";

/// Whether Codex refused because another process is writing the thread (Codex keeps one
/// writer per thread across processes). Nothing was sent, and retrying does not help until that
/// process lets go.
fn writer_busy(message: &str) -> bool {
    ExecFailure::upstream(message, FailureKind::Unknown).kind == FailureKind::WriterBusy
}

fn server_error(error: &Value) -> String {
    let detail = error["message"]
        .as_str()
        .map_or_else(|| error.to_string(), str::to_owned);
    if writer_busy(&detail) {
        format!(
            "another Codex process is writing this thread ({detail}); nothing was sent, close it there or wait"
        )
    } else {
        format!("{REJECTED}{error}")
    }
}

fn rejected(message: impl Into<String>) -> CodexError {
    CodexError {
        uncertain: false,
        answered: false,
        message: message.into(),
    }
}

fn answered(message: impl Into<String>) -> CodexError {
    CodexError {
        uncertain: false,
        answered: true,
        message: message.into(),
    }
}

/// What the connection to the App Server reports to the Node, in the order it happened.
#[derive(Debug, Clone, PartialEq)]
pub enum ExecEvent {
    /// A connection completed its handshake.
    Connected,
    /// The connection ended, or the next one did not come up; its requests are gone.
    Disconnected,
    /// Every observed thread was read once on this connection, so any request the App Server
    /// asks again on them has arrived.
    Observed,
    /// A server request on one of the Node's threads, or on none: the Node answers it. The same
    /// message also follows as `Message`.
    Request(ServerRequest),
    /// A notification or server request as the App Server sent it.
    Message(Value),
}

/// A disconnection has a separate watch path so a full data queue cannot hide it. Data
/// carries its connection generation; readback replaces stale notifications after failure.
#[derive(Clone)]
pub struct EventSender {
    queue: transport::Sender<(u64, ExecEvent)>,
    epoch: Arc<AtomicU64>,
    failure: watch::Sender<u64>,
}
pub struct EventReceiver {
    queue: transport::Receiver<(u64, ExecEvent)>,
    failure: watch::Receiver<u64>,
    epoch: u64,
}

fn event_bytes(event: &ExecEvent) -> usize {
    let payload = match event {
        ExecEvent::Message(value) => transport::value_bytes(value),
        ExecEvent::Request(request) => transport::value_bytes(&request.params)
            .saturating_add(request.method.capacity())
            .saturating_add(request.thread_id.as_ref().map_or(0, String::capacity))
            .saturating_add(rpc_id_bytes(&request.id)),
        _ => 0,
    };
    std::mem::size_of::<ExecEvent>().saturating_add(payload)
}
fn rpc_id_bytes(id: &RpcId) -> usize {
    match id {
        RpcId::String(id) => id.capacity(),
        RpcId::Number(_) => 0,
    }
}

pub fn event_channel() -> (EventSender, EventReceiver) {
    event_channel_with_limits(transport::QUEUE_ITEMS, transport::QUEUE_BYTES)
}
fn event_channel_with_limits(items: usize, bytes: usize) -> (EventSender, EventReceiver) {
    let (queue, receiver) = transport::channel(items, bytes, |(_, event)| {
        event_bytes(event).saturating_add(8)
    });
    let (failure, failures) = watch::channel(0);
    (
        EventSender {
            queue,
            epoch: Arc::new(AtomicU64::new(0)),
            failure,
        },
        EventReceiver {
            queue: receiver,
            failure: failures,
            epoch: 0,
        },
    )
}
impl EventSender {
    fn send(&self, event: ExecEvent) -> Result<(), String> {
        if event == ExecEvent::Disconnected {
            let epoch = self.epoch.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
            self.failure.send_replace(epoch);
            return Ok(());
        }
        self.queue
            .try_send((self.epoch.load(Ordering::Acquire), event))
            .map_err(|error| error.to_string())
    }
}
impl EventReceiver {
    fn disconnected(&mut self) -> Option<ExecEvent> {
        if *self.failure.borrow() != self.epoch {
            self.epoch = *self.failure.borrow_and_update();
            return Some(ExecEvent::Disconnected);
        }
        None
    }
    pub fn try_recv(&mut self) -> Result<ExecEvent, mpsc::error::TryRecvError> {
        if let Some(event) = self.disconnected() {
            return Ok(event);
        }
        loop {
            let (epoch, event) = self.queue.try_recv()?;
            if epoch >= self.epoch {
                return Ok(event);
            }
        }
    }
    pub async fn recv(&mut self) -> Option<ExecEvent> {
        loop {
            if let Some(event) = self.disconnected() {
                return Some(event);
            }
            tokio::select! {
                biased;
                changed = self.failure.changed(), if self.failure.has_changed().is_ok() => {
                    if changed.is_ok() {
                        self.epoch = *self.failure.borrow_and_update();
                        return Some(ExecEvent::Disconnected);
                    }
                }
                event = self.queue.recv() => match event {
                    Some((epoch, event)) if epoch >= self.epoch => return Some(event),
                    Some(_) => continue,
                    None => return None,
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ServerRequest {
    pub id: RpcId,
    pub method: String,
    pub thread_id: Option<String>,
    pub params: Value,
}

#[derive(Clone)]
pub struct CodexClient {
    commands: transport::Sender<Command>,
    cache: Arc<RwLock<Cache>>,
    observed_threads: watch::Sender<BTreeSet<String>>,
}

impl CodexClient {
    /// Connects to whatever socket `endpoint` names and follows it when it changes; `None` stays
    /// disconnected. Setting the same path again cuts a reconnect backoff short.
    pub fn start(endpoint: watch::Receiver<Option<PathBuf>>, events: EventSender) -> Self {
        let (commands, receiver) = command_channel();
        let cache = Arc::new(RwLock::new(Cache::default()));
        let (observed_threads, observed) = watch::channel(BTreeSet::new());
        tokio::spawn(connection_loop(
            endpoint,
            receiver,
            observed,
            cache.clone(),
            events,
        ));
        Self {
            commands,
            cache,
            observed_threads,
        }
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, CodexError> {
        validate_request(method, &params)?;
        self.send(NativeCall {
            method: method.into(),
            params,
        })
        .await
    }

    async fn send(&self, call: NativeCall) -> Result<Value, CodexError> {
        let uncertain = call.uncertain();
        let (reply, response) = oneshot::channel();
        self.commands
            .try_send(Command::Call(Execute { call, reply }))
            .map_err(|error| rejected(format!("Codex command was not queued: {error}")))?;
        response
            .await
            .map(|result| result.map(|held: transport::HeldJson| held.value))
            .unwrap_or_else(|_| {
                Err(CodexError {
                    uncertain,
                    answered: false,
                    message: "Codex adapter stopped before returning a result".into(),
                })
            })
    }

    pub fn set_observed_threads(&self, threads: Vec<String>) -> Result<(), CodexError> {
        for thread in &threads {
            vibeface_protocol::validate_id(thread).map_err(rejected)?;
        }
        self.observed_threads
            .send_replace(threads.into_iter().collect());
        Ok(())
    }

    pub async fn snapshot(&self) -> Value {
        self.cache.read().await.snapshot()
    }

    pub async fn connection_state(&self) -> Value {
        self.cache.read().await.connection.clone()
    }

    /// What the web shows: connection, each thread's status, plan, reasoning summary and token
    /// usage, and rate limits. Commands, output, diffs and changed files stay out.
    pub async fn status(&self) -> Value {
        let cache = self.cache.read().await;
        let threads: Vec<Value> = cache
            .threads
            .iter()
            .map(|(id, thread)| {
                json!({"thread_id":id,"name":thread.name,"status":thread.status,"cwd":thread.cwd,
                    "plan":thread.plan,"reasoning":thread.reasoning,"token_usage":thread.token_usage})
            })
            .collect();
        json!({"connection":cache.connection,"threads":threads,"rate_limits":cache.rate_limits})
    }

    /// Answers a server request this connection received and still holds. Fails when it was
    /// answered already or the connection that carried it is gone.
    pub async fn respond(
        &self,
        id: &Value,
        result: Result<Value, Value>,
        decision: &str,
    ) -> Result<(), CodexError> {
        let id: RpcId = serde_json::from_value(id.clone())
            .map_err(|_| rejected("invalid server request ID"))?;
        let (reply, response) = oneshot::channel();
        self.commands
            .try_send(Command::Respond(Respond {
                id,
                result,
                decision: decision.into(),
                reply,
            }))
            .map_err(|error| rejected(format!("Codex command was not queued: {error}")))?;
        response.await.unwrap_or_else(|_| {
            Err(CodexError {
                uncertain: true,
                answered: false,
                message: "Codex adapter stopped before confirming the server response".into(),
            })
        })
    }
}

struct NativeCall {
    method: String,
    params: Value,
}

impl NativeCall {
    fn uncertain(&self) -> bool {
        methods::access(&self.method) != methods::Access::Read
    }
}

fn validate_request(method: &str, params: &Value) -> Result<(), CodexError> {
    if method.is_empty() || method.len() > 256 || method.chars().any(char::is_control) {
        return Err(rejected("invalid native method"));
    }
    transport::json(params, 1_048_576).map_err(|error| rejected(error.to_string()))?;
    Ok(())
}

struct Execute {
    call: NativeCall,
    reply: oneshot::Sender<Result<transport::HeldJson, CodexError>>,
}

struct Respond {
    id: RpcId,
    result: Result<Value, Value>,
    decision: String,
    reply: oneshot::Sender<Result<(), CodexError>>,
}

enum Command {
    Call(Execute),
    Respond(Respond),
}

impl Command {
    fn reject(self, message: &str) {
        match self {
            Self::Call(execute) => {
                let _ = execute.reply.send(Err(rejected(message)));
            }
            Self::Respond(respond) => {
                let _ = respond.reply.send(Err(rejected(message)));
            }
        }
    }
}

fn command_bytes(command: &Command) -> usize {
    let payload = match command {
        Command::Call(execute) => execute
            .call
            .method
            .capacity()
            .saturating_add(transport::value_bytes(&execute.call.params)),
        Command::Respond(respond) => rpc_id_bytes(&respond.id)
            .saturating_add(respond.decision.capacity())
            .saturating_add(transport::value_bytes(match &respond.result {
                Ok(value) | Err(value) => value,
            })),
    };
    std::mem::size_of::<Command>().saturating_add(payload)
}
fn command_channel() -> (transport::Sender<Command>, transport::Receiver<Command>) {
    transport::channel(
        transport::QUEUE_ITEMS,
        transport::QUEUE_BYTES,
        command_bytes,
    )
}
fn write_bytes(write: &Write) -> usize {
    let bytes = match write {
        Write::Message(message) => message.len(),
        Write::Response {
            message,
            method,
            thread,
            decision,
            ..
        } => message
            .len()
            .saturating_add(method.capacity())
            .saturating_add(thread.as_ref().map_or(0, String::capacity))
            .saturating_add(decision.capacity()),
    };
    std::mem::size_of::<Write>().saturating_add(bytes)
}
fn writer_channel() -> (transport::Sender<Write>, transport::Receiver<Write>) {
    transport::channel(transport::QUEUE_ITEMS, transport::QUEUE_BYTES, write_bytes)
}
fn wire(value: &Value) -> Result<Message, String> {
    let bytes =
        transport::json(value, transport::FRAME_BYTES).map_err(|error| error.to_string())?;
    Ok(Message::Text(
        String::from_utf8(bytes)
            .expect("JSON serialization is UTF-8")
            .into(),
    ))
}

enum Write {
    Message(Message),
    Response {
        message: Message,
        method: String,
        thread: Option<String>,
        decision: String,
        reply: oneshot::Sender<Result<(), CodexError>>,
    },
}

struct AbortWriter(tokio::task::AbortHandle);
impl Drop for AbortWriter {
    fn drop(&mut self) {
        self.0.abort();
    }
}

const TEXT_LIMIT: usize = 16_384;
const VALUE_LIMIT: usize = 16_384;
const ITEM_LIMIT: usize = 200;
const HIDDEN_LIMIT: usize = ITEM_LIMIT;
const RING_LIMIT: usize = 20;
const THREAD_CACHE_LIMIT: usize = 1024;

/// Large payloads (audio, long output) are kept as a marker so the state stays small.
fn bounded(value: &Value) -> Value {
    if value.to_string().len() <= VALUE_LIMIT {
        value.clone()
    } else {
        json!({"truncated":true})
    }
}

fn append(target: &mut Value, delta: &str) {
    let mut text = target.as_str().unwrap_or_default().to_owned();
    if text.len() < TEXT_LIMIT {
        text.push_str(delta);
    }
    *target = json!(text);
}

fn push_ring(ring: &mut VecDeque<Value>, value: Value) {
    if ring.len() == RING_LIMIT {
        ring.pop_front();
    }
    ring.push_back(value);
}

/// What the client has observed about one thread. `hidden` holds diffs and command output.
#[derive(Serialize)]
struct ThreadState {
    status: Value,
    name: Option<String>,
    cwd: Option<String>,
    archived: bool,
    settings: Value,
    goal: Value,
    active_turn: Option<String>,
    last_turn: Option<Value>,
    last_assistant: Option<String>,
    last_error: Value,
    plan: Value,
    reasoning: Vec<String>,
    token_usage: Value,
    items: BTreeMap<String, Value>,
    events: BTreeMap<String, Value>,
    hidden: BTreeMap<String, Value>,
    updated_at_ms: u64,
}

impl Default for ThreadState {
    fn default() -> Self {
        Self {
            status: json!({"type":"unknown"}),
            name: None,
            cwd: None,
            archived: false,
            settings: Value::Null,
            goal: Value::Null,
            active_turn: None,
            last_turn: None,
            last_assistant: None,
            last_error: Value::Null,
            plan: Value::Null,
            reasoning: Vec::new(),
            token_usage: Value::Null,
            items: BTreeMap::new(),
            events: BTreeMap::new(),
            hidden: BTreeMap::new(),
            updated_at_ms: now_ms(),
        }
    }
}

impl ThreadState {
    fn compact_not_loaded(&mut self) {
        self.status = json!({"type":"notLoaded"});
        self.settings = Value::Null;
        self.goal = Value::Null;
        self.active_turn = None;
        self.plan = Value::Null;
        self.reasoning.clear();
        self.token_usage = Value::Null;
        self.items.clear();
        self.events.clear();
        self.hidden.clear();
    }

    fn begin_turn(&mut self, turn: &Value) {
        self.active_turn = turn["id"].as_str().map(str::to_owned);
        self.last_assistant = None;
        self.last_error = Value::Null;
        self.plan = Value::Null;
        self.reasoning.clear();
        self.items.clear();
        self.hidden.clear();
    }

    fn item(&mut self, id: &str) -> &mut Value {
        if !self.items.contains_key(id) && self.items.len() >= ITEM_LIMIT {
            if !self.hidden.contains_key("dropped_item")
                && self.hidden.len() >= HIDDEN_LIMIT
                && let Some(key) = self.hidden.keys().next().cloned()
            {
                self.hidden.remove(&key);
            }
            return self.hidden.entry("dropped_item".into()).or_default();
        }
        self.items
            .entry(id.into())
            .or_insert_with(|| json!({"id":id}))
    }
}

/// The observed state of one App Server: every notification lands here.
struct Cache {
    connection: Value,
    threads: BTreeMap<String, ThreadState>,
    requests: HashMap<RpcId, Value>,
    account: Value,
    rate_limits: Value,
    mcp: BTreeMap<String, Value>,
    apps: Value,
    skills_changed_at_ms: Option<u64>,
    warnings: VecDeque<Value>,
    events: BTreeMap<String, Value>,
    hidden: BTreeMap<String, Value>,
    /// Latest result of each thread-independent read (model list, config, account, skills...).
    reads: BTreeMap<String, Value>,
    replies: VecDeque<Value>,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            connection: json!({"state":"disconnected"}),
            threads: BTreeMap::new(),
            requests: HashMap::new(),
            account: Value::Null,
            rate_limits: Value::Null,
            mcp: BTreeMap::new(),
            apps: Value::Null,
            skills_changed_at_ms: None,
            warnings: VecDeque::new(),
            events: BTreeMap::new(),
            hidden: BTreeMap::new(),
            reads: BTreeMap::new(),
            replies: VecDeque::new(),
        }
    }
}

impl Cache {
    fn trim_threads(&mut self) {
        while self.threads.len() > THREAD_CACHE_LIMIT {
            let Some(oldest) = self
                .threads
                .iter()
                .filter(|(_, state)| state.status["type"] != "active")
                .min_by_key(|(_, state)| state.updated_at_ms)
                .map(|(id, _)| id.clone())
                .or_else(|| {
                    self.threads
                        .iter()
                        .min_by_key(|(_, state)| state.updated_at_ms)
                        .map(|(id, _)| id.clone())
                })
            else {
                break;
            };
            self.threads.remove(&oldest);
        }
    }

    fn snapshot(&self) -> Value {
        let mut requests: Vec<_> = self.requests.values().collect();
        requests.sort_by_key(|request| request["id"].to_string());
        json!({"connection":self.connection,"threads":self.threads,"pending_requests":requests,
            "account":self.account,"rate_limits":self.rate_limits,"mcp":self.mcp,"apps":self.apps,
            "skills_changed_at_ms":self.skills_changed_at_ms,"warnings":self.warnings,
            "events":self.events,"hidden":self.hidden,"reads":self.reads,"replies":self.replies})
    }

    fn disconnect(&mut self, reason: &str) {
        self.connection = json!({"state":"disconnected","error":reason,"at_ms":now_ms()});
        self.requests.clear();
        for state in self.threads.values_mut() {
            state.status = json!({"type":"unknown"});
        }
    }

    fn observe_thread(&mut self, thread: &Value) {
        let Some(id) = thread["id"].as_str() else {
            return;
        };
        let state = self.threads.entry(id.into()).or_default();
        state.status = thread
            .get("status")
            .cloned()
            .unwrap_or(json!({"type":"unknown"}));
        if state.status["type"] == "notLoaded" {
            state.compact_not_loaded();
        }
        if let Some(name) = thread["name"].as_str() {
            state.name = Some(name.into());
        }
        if let Some(cwd) = thread["cwd"].as_str() {
            state.cwd = Some(cwd.into());
        }
        state.updated_at_ms = now_ms();
        if let Some(turns) = thread["turns"].as_array() {
            for turn in turns {
                observe_turn(state, turn);
            }
        }
        self.trim_threads();
    }

    /// A read without a thread is global state worth keeping: models, config, account, skills.
    fn observe_read(&mut self, method: &str, params: &Value, result: &Value) {
        if methods::access(method) == methods::Access::Read && params.get("threadId").is_none() {
            self.reads.insert(method.into(), bounded(result));
        }
        if method == "account/read" {
            self.account = json!({"type":result["account"]["type"],"planType":result["account"]["planType"],
                "requiresOpenaiAuth":result["requiresOpenaiAuth"]});
            self.reads.remove(method);
        }
    }

    fn replied(&mut self, method: &str, thread: Option<&str>, decision: &str) {
        let reply = json!({"method":method,"threadId":thread,"decision":decision,"at_ms":now_ms()});
        push_ring(&mut self.replies, reply);
    }

    fn observe_event(&mut self, event: &Value) {
        let Some(method) = event["method"].as_str() else {
            return;
        };
        let request = request_id(event);
        if let Some(id) = &request {
            self.requests.insert(id.clone(), event.clone());
        }
        let params = &event["params"];
        let thread = params["threadId"].as_str();
        match (methods::category(method), thread) {
            (Some(Category::Request), _) => {
                if let Ok(id) = serde_json::from_value::<RpcId>(params["requestId"].clone()) {
                    self.requests.remove(&id);
                }
            }
            (Some(Category::Account), _) if method == "account/updated" => {
                self.account["authMode"] = params["authMode"].clone();
                self.account["planType"] = params["planType"].clone();
            }
            (Some(Category::RateLimits), _) => self.rate_limits = bounded(&params["rateLimits"]),
            (Some(Category::Apps), _) => self.apps = bounded(&params["data"]),
            (Some(Category::Skills), _) => self.skills_changed_at_ms = Some(now_ms()),
            (Some(Category::Mcp), _) if method == "mcpServer/startupStatus/updated" => {
                if let Some(name) = params["name"].as_str() {
                    self.mcp.insert(name.into(), bounded(params));
                }
            }
            (Some(Category::Warning), _) => {
                push_ring(
                    &mut self.warnings,
                    json!({"method":method,"params":bounded(params),"at_ms":now_ms()}),
                );
            }
            (Some(Category::Output), None) => {
                if self.hidden.len() < HIDDEN_LIMIT || self.hidden.contains_key(method) {
                    self.hidden.insert(method.into(), bounded(params));
                }
            }
            (_, None) if method == "thread/started" => {}
            (_, None) if self.events.len() < HIDDEN_LIMIT || self.events.contains_key(method) => {
                self.events.insert(method.into(), bounded(params));
            }
            _ => {}
        }
        if method == "thread/started" {
            self.observe_thread(&params["thread"]);
        }
        let Some(id) = thread else {
            return;
        };
        let state = self.threads.entry(id.into()).or_default();
        state.updated_at_ms = now_ms();
        let item_id = params["itemId"].as_str();
        match method {
            "thread/status/changed" if params["status"]["type"] == "notLoaded" => {
                state.compact_not_loaded()
            }
            "thread/status/changed" => state.status = params["status"].clone(),
            "thread/name/updated" => state.name = params["threadName"].as_str().map(str::to_owned),
            "thread/archived" => state.archived = true,
            "thread/unarchived" => state.archived = false,
            "thread/closed" | "thread/deleted" => state.compact_not_loaded(),
            "thread/settings/updated" => state.settings = bounded(&params["threadSettings"]),
            "thread/goal/updated" => state.goal = bounded(&params["goal"]),
            "thread/goal/cleared" => state.goal = Value::Null,
            "thread/tokenUsage/updated" => state.token_usage = bounded(&params["tokenUsage"]),
            "turn/started" => {
                state.status = json!({"type":"active","activeFlags":[]});
                state.begin_turn(&params["turn"]);
                observe_turn(state, &params["turn"]);
            }
            "turn/completed" => {
                observe_turn(state, &params["turn"]);
                state.active_turn = None;
                let ended = turn_snapshot(&params["turn"])
                    .status
                    .is_some_and(|status| status.ended());
                state.status = json!({"type": if ended { "idle" } else { "unknown" }});
            }
            "error" => state.last_error = bounded(params),
            "turn/plan/updated" => {
                state.plan = json!({"turnId":params["turnId"],"explanation":params["explanation"],"steps":bounded(&params["plan"])});
            }
            "item/started" | "item/completed" => {
                if let Some(id) = params["item"]["id"].as_str() {
                    *state.item(id) = bounded(&params["item"]);
                }
                if method == "item/completed" {
                    observe_assistant(state, &params["item"]);
                }
            }
            "item/agentMessage/delta" | "item/plan/delta" => {
                if let (Some(id), Some(delta)) = (item_id, params["delta"].as_str()) {
                    append(&mut state.item(id)["text"], delta);
                }
            }
            "item/reasoning/summaryPartAdded" | "item/reasoning/summaryTextDelta" => {
                let index = params["summaryIndex"].as_u64().unwrap_or(0) as usize;
                if index < 64 {
                    if state.reasoning.len() <= index {
                        state.reasoning.resize(index + 1, String::new());
                    }
                    if let Some(delta) = params["delta"].as_str()
                        && state.reasoning[index].len() < TEXT_LIMIT
                    {
                        state.reasoning[index].push_str(delta);
                    }
                }
            }
            "turn/diff/updated" => {
                if state.hidden.len() < HIDDEN_LIMIT || state.hidden.contains_key("diff") {
                    state.hidden.insert("diff".into(), bounded(&params["diff"]));
                }
            }
            method if methods::category(method) == Some(Category::Output) => {
                if let (Some(id), Some(delta)) = (item_id, params["delta"].as_str()) {
                    let key = format!("output:{id}");
                    if state.hidden.contains_key(&key) || state.hidden.len() < HIDDEN_LIMIT {
                        append(state.hidden.entry(key).or_default(), delta);
                    }
                } else if state.hidden.len() < HIDDEN_LIMIT || state.hidden.contains_key(method) {
                    state.hidden.insert(method.into(), bounded(params));
                }
            }
            method
                if request.is_some()
                    && (method.ends_with("requestApproval")
                        || method == "item/tool/requestUserInput") =>
            {
                if let Some(turn) = params["turnId"].as_str() {
                    let terminal = state.last_turn.as_ref().is_some_and(|known| {
                        known["id"] == turn
                            && turn_snapshot(known)
                                .status
                                .is_some_and(|status| status.ended())
                    });
                    if !terminal {
                        if state
                            .last_turn
                            .as_ref()
                            .is_none_or(|known| known["id"] != turn)
                        {
                            state.last_assistant = None;
                        }
                        state.status = json!({"type":"active","activeFlags":[]});
                        state.last_turn = Some(
                            json!({"id":turn,"status":TurnStatus::InProgress.as_str(),"error":null}),
                        );
                    }
                }
            }
            "thread/started" | "serverRequest/resolved" => {}
            method => {
                state.events.insert(method.into(), bounded(params));
            }
        }
        self.trim_threads();
    }
}

fn observe_turn(state: &mut ThreadState, turn: &Value) {
    if turn["id"].is_string() {
        state.last_turn =
            Some(json!({"id":turn["id"],"status":turn["status"],"error":turn["error"]}));
    }
    if let Some(items) = turn["items"].as_array() {
        for item in items {
            observe_assistant(state, item);
        }
    }
}

fn observe_assistant(state: &mut ThreadState, item: &Value) {
    if item["type"] == "agentMessage"
        && (item["phase"].is_null() || item["phase"] == "final_answer")
        && let Some(text) = item["text"].as_str()
    {
        state.last_assistant = Some(text.chars().take(4_000).collect());
    }
}

fn response(id: &RpcId, result: &Result<Value, Value>) -> Value {
    match result {
        Ok(result) => json!({"id":id,"result":result}),
        Err(error) => json!({"id":id,"error":error}),
    }
}

fn request_id(message: &Value) -> Option<RpcId> {
    message.get("method")?.as_str()?;
    serde_json::from_value(message.get("id")?.clone()).ok()
}

enum PendingKind {
    Initialize,
    Request(Execute),
    ObserveThread(String),
    ObserveTurns(String),
    SubscribeThread(String),
}

struct Pending {
    kind: PendingKind,
    deadline: Instant,
    uncertain: bool,
}

#[derive(Default)]
struct Session {
    next_id: u64,
    ready: bool,
    pending: HashMap<RpcId, Pending>,
    subscribed: HashSet<String>,
    snapshotted: HashSet<String>,
    resuming: HashSet<String>,
    /// Threads another process writes: they cannot be resumed here, so their turns are read.
    polled: HashSet<String>,
    retry_observation_at: HashMap<String, Instant>,
    /// Every observed thread was read once on this connection, so any request the App Server
    /// asks again on them has arrived.
    observed_once: bool,
}

impl Session {
    fn request(
        &mut self,
        writer: &transport::Sender<Write>,
        method: &str,
        params: Value,
        kind: PendingKind,
        uncertain: bool,
    ) -> Result<(), String> {
        let size = |kind: &PendingKind| {
            std::mem::size_of::<Pending>().saturating_add(match kind {
                PendingKind::Request(execute) => execute
                    .call
                    .method
                    .capacity()
                    .saturating_add(transport::value_bytes(&execute.call.params)),
                PendingKind::ObserveThread(id)
                | PendingKind::ObserveTurns(id)
                | PendingKind::SubscribeThread(id) => id.capacity(),
                PendingKind::Initialize => 0,
            })
        };
        let held = self.pending.values().fold(0usize, |bytes, pending| {
            bytes.saturating_add(size(&pending.kind))
        });
        let added = size(&kind);
        if self.pending.len() >= transport::QUEUE_ITEMS
            || added > transport::QUEUE_BYTES.saturating_sub(held)
        {
            if let PendingKind::Request(execute) = kind {
                let _ = execute.reply.send(Err(rejected(
                    "Codex request was not written: pending RPC budget exhausted",
                )));
            }
            return Err("Codex pending RPC budget exhausted".into());
        }
        self.next_id += 1;
        let id = RpcId::String(format!("vibeface-{}", self.next_id));
        let message = json!({"id":id,"method":method,"params":params});
        self.pending.insert(
            id,
            Pending {
                kind,
                uncertain,
                deadline: Instant::now() + RPC_TIMEOUT,
            },
        );
        writer
            .try_send(Write::Message(wire(&message)?))
            .map_err(|error| format!("Codex writer unavailable: {error}"))
    }

    fn command(
        &mut self,
        writer: &transport::Sender<Write>,
        execute: Execute,
    ) -> Result<(), String> {
        let method = execute.call.method.clone();
        let params = execute.call.params.clone();
        let uncertain = execute.call.uncertain();
        self.request(
            writer,
            &method,
            params,
            PendingKind::Request(execute),
            uncertain,
        )
    }

    fn observe_threads(
        &mut self,
        writer: &transport::Sender<Write>,
        threads: &BTreeSet<String>,
    ) -> Result<(), String> {
        self.subscribed.retain(|id| threads.contains(id));
        self.snapshotted.retain(|id| threads.contains(id));
        self.resuming.retain(|id| threads.contains(id));
        self.polled.retain(|id| threads.contains(id));
        if !self.ready {
            return Ok(());
        }
        self.retry_observation_at
            .retain(|id, _| threads.contains(id));
        for id in threads {
            if (self.subscribed.contains(id) && self.snapshotted.contains(id))
                || self.resuming.contains(id)
                || self
                    .retry_observation_at
                    .get(id)
                    .is_some_and(|at| *at > Instant::now())
            {
                continue;
            }
            if self.pending.len() >= transport::QUEUE_ITEMS {
                break;
            }
            self.resuming.insert(id.clone());
            self.request(
                writer,
                "thread/read",
                json!({"threadId":id,"includeTurns":false}),
                PendingKind::ObserveThread(id.clone()),
                false,
            )?;
        }
        Ok(())
    }

    fn fail(&mut self, pending: Pending, reason: &str, uncertain: bool) {
        match pending.kind {
            PendingKind::Request(execute) => {
                let _ = execute.reply.send(Err(CodexError {
                    uncertain: uncertain && pending.uncertain,
                    answered: !uncertain,
                    message: reason.into(),
                }));
            }
            PendingKind::SubscribeThread(thread) if writer_busy(reason) => {
                self.resuming.remove(&thread);
                self.polled.insert(thread);
            }
            PendingKind::SubscribeThread(thread)
            | PendingKind::ObserveThread(thread)
            | PendingKind::ObserveTurns(thread) => {
                self.resuming.remove(&thread);
                self.retry_observation_at
                    .insert(thread, Instant::now() + Duration::from_secs(5));
            }
            PendingKind::Initialize => {}
        }
    }

    fn disconnect(&mut self, reason: &str) {
        for (_, pending) in std::mem::take(&mut self.pending) {
            self.fail(pending, reason, true);
        }
        self.subscribed.clear();
        self.snapshotted.clear();
        self.ready = false;
    }
}

/// Waits for the next endpoint change; a dropped sender never changes it again.
async fn endpoint_changed(endpoint: &mut watch::Receiver<Option<PathBuf>>) {
    if endpoint.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
}

async fn connection_loop(
    mut endpoint: watch::Receiver<Option<PathBuf>>,
    mut commands: transport::Receiver<Command>,
    observed: watch::Receiver<BTreeSet<String>>,
    cache: Arc<RwLock<Cache>>,
    events: EventSender,
) {
    let mut backoff = 1;
    let mut disconnected = false;
    loop {
        let socket = endpoint.borrow_and_update().clone();
        if socket.is_none() {
            if !disconnected {
                cache
                    .write()
                    .await
                    .disconnect("no Codex App Server is selected");
                let _ = events.send(ExecEvent::Disconnected);
                disconnected = true;
            }
            loop {
                tokio::select! {
                    () = endpoint_changed(&mut endpoint) => break,
                    command = commands.recv() => match command {
                        Some(command) => command.reject("Codex is disconnected"),
                        None => return,
                    }
                }
            }
            backoff = 1;
            continue;
        }
        let connect = async {
            match &socket {
                Some(socket) => connect(socket).await,
                None => Err("no Codex App Server is selected".to_string()),
            }
        };
        tokio::pin!(connect);
        let result = loop {
            tokio::select! {
                result = &mut connect => break result,
                command = commands.recv() => match command {
                    Some(command) => command.reject("Codex is disconnected"),
                    None => return,
                }
            }
        };
        let reason = match result {
            Ok(stream) => {
                let session = run_session(stream, &mut commands, &observed, &cache, &events);
                tokio::pin!(session);
                let reason = loop {
                    tokio::select! {
                        reason = &mut session => break reason,
                        () = endpoint_changed(&mut endpoint) => {
                            if *endpoint.borrow() != socket {
                                break "the Codex App Server endpoint changed".to_string();
                            }
                        }
                    }
                };
                if cache.read().await.connection["state"] == "connected" {
                    backoff = 1;
                }
                reason
            }
            Err(reason) => reason,
        };
        cache.write().await.disconnect(&reason);
        let _ = events.send(ExecEvent::Disconnected);
        disconnected = true;
        if endpoint.borrow().is_none() {
            continue;
        }
        let delay = tokio::time::sleep(Duration::from_secs(backoff));
        tokio::pin!(delay);
        loop {
            tokio::select! {
                _ = &mut delay => break,
                () = endpoint_changed(&mut endpoint) => {
                    backoff = 0;
                    break;
                }
                command = commands.recv() => match command {
                    Some(command) => command.reject("Codex is disconnected"),
                    None => return,
                }
            }
        }
        backoff = (backoff * 2).clamp(1, 30);
    }
}

async fn run_session<S>(
    stream: WebSocketStream<S>,
    commands: &mut transport::Receiver<Command>,
    observed: &watch::Receiver<BTreeSet<String>>,
    cache: &Arc<RwLock<Cache>>,
    events: &EventSender,
) -> String
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sink, mut reader) = stream.split();
    let (writer, mut writes) = writer_channel();
    let writer_cache = cache.clone();
    let writer_task = tokio::spawn(async move {
        while let Some(write) = writes.recv().await {
            let (message, response) = match write {
                Write::Message(message) => (message, None),
                Write::Response {
                    message,
                    method,
                    thread,
                    decision,
                    reply,
                } => (message, Some((method, thread, decision, reply))),
            };
            let result = timeout(RPC_TIMEOUT, sink.send(message))
                .await
                .map_err(|_| "Codex write timed out".to_string())
                .and_then(|result| result.map_err(|error| error.to_string()));
            if let Some((method, thread, decision, reply)) = response {
                match &result {
                    Ok(()) => {
                        writer_cache
                            .write()
                            .await
                            .replied(&method, thread.as_deref(), &decision);
                        let _ = reply.send(Ok(()));
                    }
                    Err(reason) => {
                        let _ = reply.send(Err(CodexError {
                            uncertain: true,
                            answered: false,
                            message: reason.clone(),
                        }));
                    }
                }
            }
            result?;
        }
        Ok::<(), String>(())
    });
    let _abort_writer = AbortWriter(writer_task.abort_handle());
    let mut writer_task = writer_task;
    let responses = transport::JsonBudget::new(transport::QUEUE_BYTES);
    let mut state = Session::default();
    let _ = state.request(
        &writer,
        "initialize",
        initialize_params("Vibeface Rust Bridge"),
        PendingKind::Initialize,
        false,
    );
    let mut ticker = tokio::time::interval(Duration::from_millis(250));
    let reason = loop {
        tokio::select! {
            writer_result = &mut writer_task => {
                break match writer_result {
                    Ok(Err(reason)) => reason,
                    Ok(Ok(())) => "Codex writer stopped".into(),
                    Err(error) => error.to_string(),
                };
            }
            command = commands.recv() => {
                let Some(command) = command else { break "Codex adapter stopped".into() };
                if !state.ready {
                    command.reject("Codex is initializing");
                    continue;
                }
                match command {
                    Command::Call(execute) => if let Err(reason) = state.command(&writer, execute) { break reason; },
                    Command::Respond(respond) => {
                        let mut observed_cache = cache.write().await;
                        let Some(request) = observed_cache.requests.remove(&respond.id) else {
                            let _ = respond.reply.send(Err(rejected("the request is no longer waiting for an answer")));
                            continue;
                        };
                        let message = match wire(&response(&respond.id, &respond.result)) {
                            Ok(message) => message,
                            Err(reason) => { let _ = respond.reply.send(Err(rejected(reason.clone()))); break reason; }
                        };
                        let write = Write::Response { message,
                            method: request["method"].as_str().unwrap_or_default().into(),
                            thread: request["params"]["threadId"].as_str().map(str::to_owned),
                            decision: respond.decision, reply: respond.reply };
                        drop(observed_cache);
                        if let Err(error) = writer.try_send(write) { break error.to_string(); }
                    }
                }
            }
            message = reader.next() => {
                let text = match message {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Ping(data))) => {
                        if writer.try_send(Write::Message(Message::Pong(data))).is_err() { break "Codex writer stopped".into(); }
                        continue;
                    }
                    Some(Ok(Message::Close(_))) | None => break "Codex connection closed".into(),
                    Some(Err(error)) => break error.to_string(),
                    _ => continue,
                };
                let message: Value = match serde_json::from_str(&text) {
                    Ok(message) => message,
                    Err(error) => break format!("invalid Codex message: {error}"),
                };
                if let Some(method) = message["method"].as_str() {
                    let mut observed_cache = cache.write().await;
                    if let Some(id) = request_id(&message) {
                        let retained = observed_cache.requests.iter().filter(|(key, _)| **key != id)
                            .fold(0usize, |bytes, (key, value)| bytes.saturating_add(128).saturating_add(rpc_id_bytes(key)).saturating_add(transport::value_bytes(value)));
                        let added = 128usize.saturating_add(rpc_id_bytes(&id)).saturating_add(transport::value_bytes(&message));
                        if (observed_cache.requests.len() >= transport::QUEUE_ITEMS && !observed_cache.requests.contains_key(&id))
                            || added > transport::QUEUE_BYTES.saturating_sub(retained) {
                            break "Codex server request budget exhausted; reconnect to reconcile".into();
                        }
                    }
                    observed_cache.observe_event(&message);
                    let thread = message["params"]["threadId"].as_str();
                    // Requests on this Node's own threads, or with no thread at all, go to the Node
                    // to answer; the rest stay with the client that opened the thread.
                    if let Some(id) = request_id(&message)
                        && thread.is_none_or(|thread| observed.borrow().contains(thread))
                        && let Err(reason) = events.send(ExecEvent::Request(ServerRequest { id, method: method.into(), thread_id: thread.map(str::to_owned), params: message["params"].clone() }))
                    {
                        break reason;
                    }
                    drop(observed_cache);
                    if (message["method"] == "thread/closed" || message["method"] == "thread/unsubscribed"
                        || (message["method"] == "thread/status/changed" && message["params"]["status"]["type"] == "notLoaded"))
                        && let Some(id) = message["params"]["threadId"].as_str() {
                            state.subscribed.remove(id);
                            state.snapshotted.remove(id);
                            state.polled.remove(id);
                            state.retry_observation_at.remove(id);
                        }
                    if let Err(reason) = events.send(ExecEvent::Message(message)) { break reason; }
                    continue;
                }
                let Some(id) = message.get("id").and_then(|id| serde_json::from_value::<RpcId>(id.clone()).ok()) else { continue };
                let Some(pending) = state.pending.remove(&id) else { continue };
                if let Some(error) = message.get("error") {
                    let initialization = matches!(pending.kind, PendingKind::Initialize);
                    state.fail(pending, &server_error(error), false);
                    if initialization { break "Codex initialization rejected".into(); }
                    continue;
                }
                let Some(result) = message.get("result").cloned() else {
                    state.fail(pending, "Codex response has no result or error", true);
                    break "Codex response has no result or error".into();
                };
                match pending.kind {
                    PendingKind::Initialize => {
                        if writer.try_send(Write::Message(Message::Text(json!({"method":"initialized"}).to_string().into()))).is_err() { break "Codex writer stopped".into(); }
                        state.ready = true;
                        cache.write().await.connection = json!({"state":"connected","user_agent":result["userAgent"],"at_ms":now_ms()});
                        if let Err(reason) = events.send(ExecEvent::Connected) { break reason; }
                    }
                    PendingKind::ObserveThread(thread_id) => {
                        cache.write().await.observe_thread(&result["thread"]);
                        if !state.subscribed.contains(&thread_id) && !state.polled.contains(&thread_id)
                            && matches!(result["thread"]["status"]["type"].as_str(), Some("idle" | "active" | "systemError")) {
                            if let Err(reason) = state.request(&writer, "thread/resume", json!({"threadId":thread_id,"excludeTurns":true}), PendingKind::SubscribeThread(thread_id), false) { break reason; }
                        } else if let Err(reason) = state.request(&writer, "thread/turns/list", json!({"threadId":thread_id,"limit":20,"itemsView":"full","sortDirection":"desc"}), PendingKind::ObserveTurns(thread_id), false) { break reason; }
                    }
                    PendingKind::SubscribeThread(thread_id) => {
                        cache.write().await.observe_thread(&result["thread"]);
                        state.subscribed.insert(thread_id.clone());
                        if let Err(reason) = state.request(&writer, "thread/turns/list", json!({"threadId":thread_id,"limit":20,"itemsView":"full","sortDirection":"desc"}), PendingKind::ObserveTurns(thread_id), false) { break reason; }
                    }
                    PendingKind::ObserveTurns(thread_id) => {
                        let mut cache = cache.write().await;
                        let thread = cache.threads.entry(thread_id.clone()).or_default();
                        let snapshotted = if let Some(turns) = result["data"].as_array() {
                            for turn in turns.iter().rev() { observe_turn(thread, turn); }
                            true
                        } else { false };
                        state.resuming.remove(&thread_id);
                        if snapshotted { state.snapshotted.insert(thread_id.clone()); }
                        if state.subscribed.contains(&thread_id) && snapshotted {
                            state.retry_observation_at.remove(&thread_id);
                        } else {
                            state.retry_observation_at.insert(thread_id, Instant::now() + Duration::from_secs(5));
                        }
                        cache.trim_threads();
                    }
                    PendingKind::Request(execute) => {
                        let mut observed_cache = cache.write().await;
                        observed_cache.observe_thread(&result["thread"]);
                        observed_cache.observe_read(&execute.call.method, &execute.call.params, &result);
                        drop(observed_cache);
                        if matches!(execute.call.method.as_str(), "thread/start" | "thread/resume" | "thread/fork")
                            && let Some(id) = result["thread"]["id"].as_str() { state.subscribed.insert(id.into()); }
                        match responses.try_hold(result) {
                            Ok(result) => { let _ = execute.reply.send(Ok(result)); }
                            Err(error) => {
                                let reason = error.to_string();
                                let _ = execute.reply.send(Err(CodexError { uncertain: execute.call.uncertain(), answered: false, message: reason.clone() }));
                                break reason;
                            }
                        }
                    }
                }
            }
            _ = ticker.tick() => {
                if let Err(reason) = state.observe_threads(&writer, &observed.borrow()) { break reason; }
                if state.ready && !state.observed_once && state.resuming.is_empty() {
                    state.observed_once = true;
                    if let Err(reason) = events.send(ExecEvent::Observed) { break reason; }
                }
                let expired: Vec<_> = state.pending.iter().filter(|(_, pending)| pending.deadline <= Instant::now()).map(|(id, _)| id.clone()).collect();
                let mut initialize_expired = false;
                for id in expired {
                    if let Some(pending) = state.pending.remove(&id) {
                        initialize_expired |= matches!(pending.kind, PendingKind::Initialize);
                        state.fail(pending, "Codex request timed out; do not blindly retry mutations", true);
                    }
                }
                if initialize_expired { break "Codex initialization timed out".into(); }
            }
        }
    };
    writer_task.abort();
    state.disconnect(&reason);
    reason
}

fn websocket_config(limit: usize) -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(limit))
        .max_frame_size(Some(limit))
        .max_write_buffer_size(transport::QUEUE_BYTES)
}

async fn connect(socket: &Path) -> Result<WebSocketStream<LocalStream>, String> {
    let connect = async {
        let endpoint =
            crate::platform::ipc::Alias::resolve(socket).map_err(|error| format!("{error:#}"))?;
        let stream = LocalStream::connect(&endpoint)
            .await
            .map_err(|error| format!("{error:#}"))?;
        client_async_with_config(
            "ws://localhost/",
            stream,
            Some(websocket_config(transport::FRAME_BYTES)),
        )
        .await
        .map(|(stream, _)| stream)
        .map_err(|error| error.to_string())
    };
    timeout(Duration::from_secs(10), connect)
        .await
        .map_err(|_| "Codex connection timed out".to_string())?
}

fn initialize_params(title: &str) -> Value {
    json!({"clientInfo":{"name":"vibeface","title":title,"version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}})
}

/// A short-lived connection for one caller, such as the Agent's CLI. It leaves server requests to
/// the Node, which holds a lasting connection to every thread it watches.
pub struct DirectSession {
    stream: WebSocketStream<LocalStream>,
    next_id: u64,
    /// Threads started on this connection. They have no rollout before their first turn, so they
    /// are not resumed.
    started: HashSet<String>,
    /// Notifications that arrived while a request waited for its answer, oldest first.
    arrived: VecDeque<(Value, usize)>,
    arrived_bytes: usize,
    poisoned: bool,
    /// The `userAgent` the App Server answered `initialize` with.
    pub user_agent: String,
}

impl DirectSession {
    pub async fn connect(socket: &Path) -> Result<Self, CodexError> {
        let stream = connect(socket).await.map_err(rejected)?;
        let mut session = Self {
            stream,
            next_id: 0,
            started: HashSet::new(),
            arrived: VecDeque::new(),
            arrived_bytes: 0,
            poisoned: false,
            user_agent: String::new(),
        };
        let initialized = session
            .call("initialize", initialize_params("Vibeface Agent CLI"))
            .await
            .map_err(|error| rejected(error.message))?;
        session.user_agent = initialized["userAgent"].as_str().unwrap_or_default().into();
        session
            .stream
            .send(Message::Text(
                json!({"method":"initialized"}).to_string().into(),
            ))
            .await
            .map_err(|error| rejected(error.to_string()))?;
        Ok(session)
    }

    pub async fn request(&mut self, method: &str, params: Value) -> Result<Value, CodexError> {
        validate_request(method, &params)?;
        let result = self.call(method, params).await?;
        if method == "thread/start"
            && let Some(id) = result["thread"]["id"].as_str()
        {
            self.started.insert(id.to_owned());
        }
        Ok(result)
    }

    /// `thread/resume` to receive a thread's events. A thread without a rollout yet is retried
    /// until its first turn persists one.
    pub async fn subscribe(&mut self, thread: &str) -> Result<Value, CodexError> {
        loop {
            match self
                .request("thread/resume", json!({"threadId":thread}))
                .await
            {
                Err(error) if failure::no_rollout(&error.message) => {
                    tokio::time::sleep(Duration::from_secs(1)).await
                }
                result => return result,
            }
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value, CodexError> {
        if self.poisoned {
            return Err(rejected("Codex connection needs a fresh readback session"));
        }
        let uncertain = methods::access(method) != methods::Access::Read;
        let lost = |message: String| CodexError {
            uncertain,
            answered: false,
            message,
        };
        self.next_id += 1;
        let id = RpcId::String(format!("vibeface-cli-{}", self.next_id));
        let message = wire(&json!({"id":id,"method":method,"params":params})).map_err(rejected)?;
        self.stream
            .send(message)
            .await
            .map_err(|error| lost(error.to_string()))?;
        let deadline = Instant::now() + RPC_TIMEOUT;
        loop {
            let text = match tokio::time::timeout_at(deadline, self.stream.next()).await {
                Err(_) => {
                    return Err(lost(
                        "Codex request timed out; do not blindly retry mutations".into(),
                    ));
                }
                Ok(Some(Ok(Message::Text(text)))) => text,
                Ok(Some(Ok(Message::Ping(data)))) => {
                    let _ = self.stream.send(Message::Pong(data)).await;
                    continue;
                }
                Ok(Some(Ok(Message::Close(_))) | None) => {
                    return Err(lost("Codex connection closed".into()));
                }
                Ok(Some(Err(error))) => return Err(lost(error.to_string())),
                Ok(Some(Ok(_))) => continue,
            };
            let message: Value =
                serde_json::from_str(&text).map_err(|error| lost(error.to_string()))?;
            if request_id(&message).is_some() {
                continue;
            }
            if message["method"].is_string() {
                let message_bytes = transport::value_bytes(&message);
                if self.arrived.len() >= transport::QUEUE_ITEMS
                    || message_bytes > transport::QUEUE_BYTES.saturating_sub(self.arrived_bytes)
                {
                    self.poisoned = true;
                    let _ = timeout(Duration::from_secs(1), self.stream.close(None)).await;
                    return Err(lost(
                        "Codex notification budget exhausted; reconcile with a fresh session"
                            .into(),
                    ));
                }
                self.arrived_bytes = self.arrived_bytes.saturating_add(message_bytes);
                self.arrived.push_back((message, message_bytes));
                continue;
            }
            if message
                .get("id")
                .and_then(|got| serde_json::from_value::<RpcId>(got.clone()).ok())
                != Some(id.clone())
            {
                continue;
            }
            if let Some(error) = message.get("error") {
                return Err(answered(server_error(error)));
            }
            return message
                .get("result")
                .cloned()
                .ok_or_else(|| lost("Codex response has no result or error".into()));
        }
    }

    /// The next notification or server request on this connection.
    pub async fn notification(&mut self) -> Result<Value, CodexError> {
        if self.poisoned {
            return Err(rejected("Codex connection needs a fresh readback session"));
        }
        if let Some((message, message_bytes)) = self.arrived.pop_front() {
            self.arrived_bytes = self.arrived_bytes.saturating_sub(message_bytes);
            return Ok(message);
        }
        loop {
            let text = match self.stream.next().await {
                Some(Ok(Message::Text(text))) => text,
                Some(Ok(Message::Ping(data))) => {
                    let _ = self.stream.send(Message::Pong(data)).await;
                    continue;
                }
                Some(Ok(Message::Close(_))) | None => {
                    return Err(rejected("Codex connection closed"));
                }
                Some(Err(error)) => return Err(rejected(error.to_string())),
                Some(Ok(_)) => continue,
            };
            let message: Value =
                serde_json::from_str(&text).map_err(|error| rejected(error.to_string()))?;
            if message["method"].is_string() {
                return Ok(message);
            }
        }
    }

    pub async fn close(mut self) {
        let _ = self.stream.close(None).await;
    }
}

/// A message for an existing thread. `client_id` is the caller's idempotency key: it travels as
/// `clientUserMessageId` and is how the send is found again.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Outgoing {
    pub thread_id: String,
    pub text: String,
    pub client_id: String,
    /// A Node-verified shared execution may only steer this turn.
    #[serde(default)]
    pub expected_turn_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    /// Local image paths, or `data:`/`http(s):` URLs.
    #[serde(default)]
    pub images: Vec<String>,
    /// Start a new turn when no expected-turn permit is present.
    #[serde(default)]
    pub start_only: bool,
    /// Run the new turn with full access and no approvals (dispatched work).
    #[serde(default)]
    pub full_access: bool,
}

/// What starting a work came to, as its sender reports it to the Node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum StartReport {
    /// The work's thread exists; nothing is sent into it yet.
    Thread { thread_id: String },
    /// The turn that carries the work's message.
    Turn { turn_id: String },
    /// Nothing was sent.
    Rejected(ExecFailure),
    /// The send may or may not have happened; sending again with the same `client_id` only
    /// reads back, and the Node reads the thread to tell.
    Unknown { reason: String },
}

fn input(outgoing: &Outgoing) -> Value {
    let mut input = vec![json!({"type":"text","text":outgoing.text,"text_elements":[]})];
    for image in &outgoing.images {
        input.push(
            if ["data:", "http://", "https://"]
                .iter()
                .any(|scheme| image.starts_with(scheme))
            {
                json!({"type":"image","url":image})
            } else {
                json!({"type":"localImage","path":image})
            },
        );
    }
    json!(input)
}

/// The turn holding the user message sent with `client_id`, if any.
fn delivered(thread: &Value, client_id: &str) -> Option<String> {
    thread["turns"].as_array()?.iter().find_map(|turn| {
        turn["items"]
            .as_array()?
            .iter()
            .any(|item| item["type"] == "userMessage" && item["clientId"] == client_id)
            .then(|| turn["id"].as_str().map(str::to_owned))?
    })
}

impl DirectSession {
    /// The turn that carries `client_id`, if the thread has it.
    pub async fn read_back(
        &mut self,
        thread: &str,
        client_id: &str,
    ) -> Result<Option<String>, CodexError> {
        let reply = self
            .request(
                "thread/read",
                json!({"threadId":thread,"includeTurns":true}),
            )
            .await?;
        Ok(delivered(&reply["thread"], client_id))
    }

    /// Resume, then steer the active turn or start one, then read back by `client_id`. A message
    /// already in the thread is reported, not sent again; an unknown result is never resent.
    /// Never `StartReport::Thread`: the thread exists already.
    pub async fn send(&mut self, outgoing: &Outgoing) -> StartReport {
        let rejected = |error: CodexError| StartReport::Rejected(error.failure());
        let started_here = self.started.contains(&outgoing.thread_id);
        // A thread without a rollout has no turns: nothing to find or steer.
        let resumed = if self.started.contains(&outgoing.thread_id) {
            json!({})
        } else {
            match self
                .request("thread/resume", json!({"threadId":outgoing.thread_id}))
                .await
            {
                Ok(resumed) => resumed,
                // Codex writes a thread's rollout when its first turn starts.
                Err(error) if failure::no_rollout(&error.message) => json!({}),
                Err(error) => return rejected(error),
            }
        };
        let report_turn = |turn_id: String| {
            if outgoing
                .expected_turn_id
                .as_ref()
                .is_some_and(|expected| *expected != turn_id)
            {
                StartReport::Unknown {
                    reason: "the message is on a different turn from its native execution permit"
                        .into(),
                }
            } else {
                StartReport::Turn { turn_id }
            }
        };
        if let Some(turn_id) = delivered(&resumed["thread"], &outgoing.client_id) {
            if started_here {
                self.started.remove(&outgoing.thread_id);
            }
            return report_turn(turn_id);
        }
        let active = (!outgoing.start_only && resumed["thread"]["status"]["type"] == "active")
            .then(|| {
                resumed["thread"]["turns"].as_array().and_then(|turns| {
                    turns
                        .iter()
                        .rev()
                        .find(|turn| turn_snapshot(turn).status == Some(TurnStatus::InProgress))
                        .and_then(|turn| turn["id"].as_str().map(str::to_owned))
                })
            })
            .flatten();
        let active = if let Some(expected) = &outgoing.expected_turn_id {
            let present = resumed["thread"]["turns"].as_array().is_some_and(|turns| {
                turns.iter().any(|turn| {
                    turn["id"].as_str() == Some(expected.as_str())
                        && turn_snapshot(turn).status == Some(TurnStatus::InProgress)
                })
            });
            if !present {
                if started_here {
                    self.started.remove(&outgoing.thread_id);
                }
                return StartReport::Rejected(ExecFailure::new(
                    FailureKind::WriterBusy,
                    "the reserved native turn is no longer active",
                ));
            }
            Some(expected.clone())
        } else {
            active
        };
        let mut steered = None;
        if let Some(turn) = &active {
            match self
                .request(
                    "turn/steer",
                    json!({"threadId":outgoing.thread_id,"expectedTurnId":turn,
                    "input":input(outgoing),"clientUserMessageId":outgoing.client_id}),
                )
                .await
            {
                Err(error) if !error.uncertain && outgoing.expected_turn_id.is_none() => {}
                result => steered = Some(result),
            }
        }
        let result = match steered {
            Some(result) => result,
            None => {
                let mut params = json!({"threadId":outgoing.thread_id,"input":input(outgoing),
                    "clientUserMessageId":outgoing.client_id});
                if let Some(model) = &outgoing.model {
                    params["model"] = json!(model);
                }
                if let Some(effort) = &outgoing.effort {
                    params["effort"] = json!(effort);
                }
                if outgoing.full_access {
                    params["approvalPolicy"] = json!("never");
                    params["sandboxPolicy"] = json!({"type":"dangerFullAccess"});
                }
                self.request("turn/start", params).await
            }
        };
        if started_here {
            self.started.remove(&outgoing.thread_id);
        }
        let sent = match result {
            Ok(reply) => reply["turn"]["id"]
                .as_str()
                .or(reply["turnId"].as_str())
                .map(str::to_owned),
            Err(error) if !error.uncertain => return rejected(error),
            Err(_) => None,
        };
        match self
            .read_back(&outgoing.thread_id, &outgoing.client_id)
            .await
        {
            Ok(Some(turn_id)) => report_turn(turn_id),
            Ok(None) => match sent {
                Some(turn_id) => report_turn(turn_id),
                None => StartReport::Unknown {
                    reason: "the message is not in the thread yet".into(),
                },
            },
            Err(error) => match sent {
                Some(turn_id) => report_turn(turn_id),
                None => StartReport::Unknown {
                    reason: error.message,
                },
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        pin::Pin,
        task::{Context as TaskContext, Poll, Waker},
    };
    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

    /// A local endpoint of this account that no other test shares.
    fn local_endpoint(name: &str) -> crate::platform::ipc::Endpoint {
        crate::platform::ipc::Endpoint::in_private_dir(
            &std::env::temp_dir(),
            &format!("vibeface-{name}-{}-{}.sock", std::process::id(), now_ms()),
        )
        .expect("a private endpoint in the temporary directory")
    }

    #[tokio::test]
    async fn full_event_queue_still_reports_disconnect_and_invalidates_old_terminal_events() {
        let (sender, mut events) = event_channel_with_limits(1, 4096);
        sender
            .send(ExecEvent::Message(json!({"method":"turn/completed"})))
            .unwrap();
        assert!(
            sender
                .send(ExecEvent::Request(ServerRequest {
                    id: RpcId::Number(7),
                    method: "approval".into(),
                    thread_id: None,
                    params: json!({})
                }))
                .is_err()
        );
        sender.send(ExecEvent::Disconnected).unwrap();
        assert_eq!(events.recv().await, Some(ExecEvent::Disconnected));
        assert!(matches!(
            events.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        sender.send(ExecEvent::Connected).unwrap();
        assert_eq!(events.recv().await, Some(ExecEvent::Connected));
        sender.send(ExecEvent::Disconnected).unwrap();
        drop(sender);
        assert_eq!(events.recv().await, Some(ExecEvent::Disconnected));
        assert_eq!(events.recv().await, None);
    }

    #[tokio::test]
    async fn event_bytes_and_command_bytes_are_bounded_without_waiting_for_consumers() {
        let event = ExecEvent::Message(
            json!({"method":"item/updated", "params":{"text":"x".repeat(1024)}}),
        );
        let (sender, mut events) = event_channel_with_limits(8, event_bytes(&event) + 8);
        sender.send(event.clone()).unwrap();
        assert!(sender.send(event).is_err());
        sender.send(ExecEvent::Disconnected).unwrap();
        assert_eq!(events.recv().await, Some(ExecEvent::Disconnected));
        assert!(events.try_recv().is_err());
        let (commands, _receiver) = transport::channel(8, 128, command_bytes);
        let client = CodexClient {
            commands,
            cache: Arc::new(RwLock::new(Cache::default())),
            observed_threads: watch::channel(BTreeSet::new()).0,
        };
        let error = client
            .request(
                "turn/start",
                json!({"threadId":"known", "input":"x".repeat(1024)}),
            )
            .await
            .unwrap_err();
        assert!(
            !error.uncertain && !error.answered,
            "queue rejection precedes any native write"
        );
    }

    #[tokio::test]
    async fn writer_pressure_is_bounded_and_pending_mutations_are_reconciled() {
        let first = Write::Message(wire(&json!({"method":"initialized"})).unwrap());
        let (writer, _receiver) = transport::channel(8, write_bytes(&first), write_bytes);
        writer.try_send(first).unwrap();
        assert!(
            writer
                .try_send(Write::Message(Message::Text("more".into())))
                .is_err()
        );
        let mut state = Session::default();
        let (reply, answer) = oneshot::channel();
        let reason = state
            .command(
                &writer,
                Execute {
                    call: NativeCall {
                        method: "turn/start".into(),
                        params: json!({"clientUserMessageId":"work"}),
                    },
                    reply,
                },
            )
            .unwrap_err();
        state.disconnect(&reason);
        let error = answer.await.unwrap().unwrap_err();
        assert!(error.uncertain && !error.answered);
        assert!(state.pending.is_empty());
    }

    #[derive(Default)]
    struct FlushState {
        held: bool,
        writer: Option<Waker>,
    }

    #[derive(Default)]
    struct FlushGate {
        state: std::sync::Mutex<FlushState>,
        entered: tokio::sync::Notify,
    }

    impl FlushGate {
        fn hold(&self) {
            self.state.lock().unwrap().held = true;
        }

        fn ready(&self, context: &TaskContext<'_>) -> bool {
            let mut state = self.state.lock().unwrap();
            if !state.held {
                return true;
            }
            state.writer = Some(context.waker().clone());
            self.entered.notify_one();
            false
        }

        fn open(&self) {
            let writer = {
                let mut state = self.state.lock().unwrap();
                state.held = false;
                state.writer.take()
            };
            if let Some(writer) = writer {
                writer.wake();
            }
        }
    }

    struct ControlledStream {
        stream: LocalStream,
        flush_gate: Option<Arc<FlushGate>>,
    }

    impl AsyncRead for ControlledStream {
        fn poll_read(
            self: Pin<&mut Self>,
            context: &mut TaskContext<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.get_mut().stream).poll_read(context, buffer)
        }
    }

    impl AsyncWrite for ControlledStream {
        fn poll_write(
            self: Pin<&mut Self>,
            context: &mut TaskContext<'_>,
            bytes: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Pin::new(&mut self.get_mut().stream).poll_write(context, bytes)
        }

        fn poll_flush(
            self: Pin<&mut Self>,
            context: &mut TaskContext<'_>,
        ) -> Poll<std::io::Result<()>> {
            let this = self.get_mut();
            if let Some(gate) = &this.flush_gate
                && !gate.ready(context)
            {
                return Poll::Pending;
            }
            Pin::new(&mut this.stream).poll_flush(context)
        }

        fn poll_shutdown(
            self: Pin<&mut Self>,
            context: &mut TaskContext<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.get_mut().stream).poll_shutdown(context)
        }
    }

    async fn controlled_session(
        events: EventSender,
        flush_gate: Option<Arc<FlushGate>>,
    ) -> (
        CodexClient,
        WebSocketStream<LocalStream>,
        tokio::task::JoinHandle<String>,
    ) {
        let (left, right) = crate::platform::ipc::pair().await.unwrap();
        let left = ControlledStream {
            stream: left,
            flush_gate,
        };
        let (client, server) = tokio::join!(
            client_async("ws://localhost/", left),
            tokio_tungstenite::accept_async(right)
        );
        let websocket = client.unwrap().0;
        let (commands, mut receiver) = command_channel();
        let cache = Arc::new(RwLock::new(Cache::default()));
        let (observed_threads, observed) = watch::channel(BTreeSet::new());
        let client = CodexClient {
            commands,
            cache: cache.clone(),
            observed_threads,
        };
        let session = tokio::spawn(async move {
            let reason = run_session(websocket, &mut receiver, &observed, &cache, &events).await;
            cache.write().await.disconnect(&reason);
            events.send(ExecEvent::Disconnected).unwrap();
            reason
        });
        let mut server = server.unwrap();
        let initialize: Value =
            serde_json::from_str(server.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        server
            .send(
                wire(&json!({"id":initialize["id"],"result":{"userAgent":"controlled"}})).unwrap(),
            )
            .await
            .unwrap();
        let initialized: Value =
            serde_json::from_str(server.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(initialized["method"], "initialized");
        (client, server, session)
    }

    #[tokio::test]
    async fn progress_pressure_disconnects_pending_mutation_without_replaying_it() {
        timeout(Duration::from_secs(3), async {
            let (sender, mut events) = event_channel_with_limits(2, 4096);
            let (client, mut server, session) = controlled_session(sender, None).await;
            assert_eq!(events.recv().await, Some(ExecEvent::Connected));
            assert_eq!(events.recv().await, Some(ExecEvent::Observed));
            let querying = client.clone();
            let pending = tokio::spawn(async move {
                querying.request("turn/start", json!({"threadId":"known", "clientUserMessageId":"same-work-id"})).await
            });
            let request: Value = serde_json::from_str(server.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(request["method"], "turn/start");
            for index in 0..3 {
                server.send(wire(&json!({"method":"item/agentMessage/delta", "params":{"threadId":"known", "delta":index.to_string()}})).unwrap()).await.unwrap();
            }
            let reason = session.await.unwrap();
            assert!(reason.contains("queue"));
            let error = pending.await.unwrap().unwrap_err();
            assert!(error.uncertain && !error.answered);
            assert_eq!(events.recv().await, Some(ExecEvent::Disconnected), "failure bypasses full progress queue");
            assert!(events.try_recv().is_err(), "old connection events cannot finish a work after disconnection");
            let error = client.request("turn/start", json!({"clientUserMessageId":"same-work-id"})).await.unwrap_err();
            assert!(!error.uncertain, "a stopped adapter cannot resubmit the work");
        }).await.unwrap();
    }

    #[tokio::test]
    async fn cancelling_session_aborts_writer_and_keeps_pending_mutation_unknown() {
        timeout(Duration::from_secs(3), async {
            let (sender, mut events) = event_channel();
            let (client, mut server, session) = controlled_session(sender, None).await;
            assert_eq!(events.recv().await, Some(ExecEvent::Connected));
            assert_eq!(events.recv().await, Some(ExecEvent::Observed));
            let pending =
                tokio::spawn(
                    async move { client.request("turn/start", json!({"threadId":"t"})).await },
                );
            let _request = server.next().await.unwrap().unwrap();
            session.abort();
            assert!(session.await.unwrap_err().is_cancelled());
            assert!(pending.await.unwrap().unwrap_err().uncertain);
            assert!(
                !matches!(server.next().await, Some(Ok(Message::Text(_)))),
                "cancelled writer never stays detached"
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn an_unflushed_server_decision_is_unknown_when_the_session_is_cancelled() {
        for cancel in [true, false] {
            timeout(Duration::from_secs(5), async {
                let (sender, mut events) = event_channel();
                let flush = Arc::new(FlushGate::default());
                let (client, mut server, session) =
                    controlled_session(sender, Some(flush.clone())).await;
                assert_eq!(events.recv().await, Some(ExecEvent::Connected));
                assert_eq!(events.recv().await, Some(ExecEvent::Observed));
                server
                    .send(
                        wire(
                            &json!({"id":"decision","method":"item/tool/requestUserInput","params":{}}),
                        )
                        .unwrap(),
                    )
                    .await
                    .unwrap();
                assert!(matches!(events.recv().await, Some(ExecEvent::Request(_))));
                assert!(matches!(events.recv().await, Some(ExecEvent::Message(_))));
                flush.hold();
                let responding = client.clone();
                let response = tokio::spawn(async move {
                    responding
                        .respond(&json!("decision"), Ok(json!({"text":"answer"})), "answer")
                        .await
                });
                flush.entered.notified().await;
                let written: Value = serde_json::from_str(
                    server.next().await.unwrap().unwrap().to_text().unwrap(),
                )
                .unwrap();
                assert_eq!(written, json!({"id":"decision","result":{"text":"answer"}}));
                assert!(
                    !response.is_finished(),
                    "queue admission cannot acknowledge an unflushed decision"
                );
                assert!(client.cache.read().await.replies.is_empty());
                if cancel {
                    session.abort();
                    assert!(session.await.unwrap_err().is_cancelled());
                    let error = response.await.unwrap().unwrap_err();
                    assert!(error.uncertain && !error.answered);
                    assert!(client.cache.read().await.replies.is_empty());
                } else {
                    flush.open();
                    response.await.unwrap().unwrap();
                    let replies = client.cache.read().await.replies.clone();
                    assert_eq!(replies.len(), 1);
                    assert_eq!(replies[0]["decision"], "answer");
                    session.abort();
                    assert!(session.await.unwrap_err().is_cancelled());
                }
            })
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn websocket_rejects_oversized_frames_before_json_intake() {
        let (left, right) = crate::platform::ipc::pair().await.unwrap();
        let (client, server) = tokio::join!(
            client_async_with_config("ws://localhost/", left, Some(websocket_config(32))),
            tokio_tungstenite::accept_async(right)
        );
        let mut client = client.unwrap().0;
        let mut server = server.unwrap();
        server
            .send(Message::Text("x".repeat(33).into()))
            .await
            .unwrap();
        let error = client.next().await.unwrap().unwrap_err();
        assert!(matches!(
            error,
            tokio_tungstenite::tungstenite::Error::Capacity(_)
        ));
    }

    #[tokio::test]
    async fn cli_notification_pressure_preserves_unknown_and_fresh_same_work_readback() {
        timeout(Duration::from_secs(5), async {
            let socket = local_endpoint("bounded-readback");
            let mut listener = crate::platform::ipc::Listener::bind(&socket).await.unwrap();
            let server = tokio::spawn(async move {
                let mut mutations = 0;
                for connection in 0..2 {
                    let stream = listener.accept().await.unwrap();
                    let mut server = tokio_tungstenite::accept_async(stream).await.unwrap();
                    let initialize = next(&mut server).await;
                    server.send(wire(&json!({"id":initialize["id"],"result":{}})).unwrap()).await.unwrap();
                    assert_eq!(next(&mut server).await["method"], "initialized");
                    let request = next(&mut server).await;
                    if connection == 0 {
                        assert_eq!(request["method"], "turn/start");
                        assert_eq!(request["params"]["clientUserMessageId"], "same-work-id");
                        mutations += 1;
                        for _ in 0..=transport::QUEUE_ITEMS {
                            server.send(wire(&json!({"method":"item/agentMessage/delta", "params":{"threadId":"known","delta":"x"}})).unwrap()).await.unwrap();
                        }
                        let _ = server.next().await;
                    } else {
                        assert_eq!(request["method"], "thread/read", "reconciliation only reads the original work");
                        server.send(wire(&json!({"id":request["id"],"result":{"thread":{"turns":[{"id":"original-turn","items":[{"type":"userMessage","clientId":"same-work-id"}]}]}}})).unwrap()).await.unwrap();
                    }
                }
                mutations
            });
            let mut session = DirectSession::connect(socket.path()).await.unwrap();
            let error = session.request("turn/start", json!({"threadId":"known","clientUserMessageId":"same-work-id","input":[]})).await.unwrap_err();
            assert!(error.uncertain && !error.answered);
            assert!(session.notification().await.is_err(), "pressure cannot silently discard terminal or request events and continue");
            drop(session);
            let mut readback = DirectSession::connect(socket.path()).await.unwrap();
            assert_eq!(readback.read_back("known", "same-work-id").await.unwrap().as_deref(), Some("original-turn"));
            assert_eq!(server.await.unwrap(), 1, "pressure never resubmits the mutation");
        }).await.unwrap();
    }

    #[tokio::test]
    async fn notifications_and_foreign_requests_flow_while_an_rpc_waits() {
        timeout(Duration::from_secs(3), async {
            let (left, right) = crate::platform::ipc::pair().await.unwrap();
            let (client, server) = tokio::join!(
                client_async("ws://localhost/", left),
                tokio_tungstenite::accept_async(right)
            );
            let websocket = client.unwrap().0;
            let (commands, mut receiver) = command_channel();
            let (events, mut received_events) = event_channel();
            let cache = Arc::new(RwLock::new(Cache::default()));
            let (observed_threads, observed) = watch::channel(BTreeSet::new());
            let client = CodexClient { commands, cache: cache.clone(), observed_threads };
            let session = tokio::spawn(async move {
                run_session(websocket, &mut receiver, &observed, &cache, &events).await
            });
            let mut server = server.unwrap();
            let initialize: Value = serde_json::from_str(server.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(initialize["method"], "initialize");
            assert_eq!(initialize["params"]["capabilities"]["experimentalApi"], true);
            assert!(initialize.get("jsonrpc").is_none());
            server.send(Message::Text(json!({"id":initialize["id"],"result":{"userAgent":"codex/0.163.0"}}).to_string().into())).await.unwrap();
            let initialized: Value = serde_json::from_str(server.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(initialized, json!({"method":"initialized"}));
            assert_eq!(received_events.recv().await.unwrap(), ExecEvent::Connected);
            assert_eq!(received_events.recv().await.unwrap(), ExecEvent::Observed, "with no thread to observe, observation ends at once");

            let querying = client.clone();
            let response = tokio::spawn(async move {
                querying.request("thread/read", json!({"threadId":"t","includeTurns":false})).await
            });
            let request: Value = serde_json::from_str(server.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(request["method"], "thread/read");
            let approval = json!({"id":27,"method":"item/commandExecution/requestApproval","params":{"threadId":"t"}});
            server.send(Message::Text(approval.to_string().into())).await.unwrap();
            assert_eq!(received_events.recv().await.unwrap(), ExecEvent::Message(approval));
            assert_eq!(client.snapshot().await["pending_requests"][0]["id"], 27);
            server.send(Message::Text(json!({"id":request["id"],"result":{"thread":{"id":"t","status":{"type":"idle"}}}}).to_string().into())).await.unwrap();
            assert_eq!(response.await.unwrap().unwrap()["thread"]["id"], "t");
            let terminal = json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"done","status":"completed","items":[]}}});
            server.send(wire(&terminal).unwrap()).await.unwrap();
            assert_eq!(received_events.recv().await, Some(ExecEvent::Message(terminal)));

            let refresh = json!({"id":28,"method":"account/chatgptAuthTokens/refresh","params":{"reason":"unauthorized"}});
            server.send(Message::Text(refresh.to_string().into())).await.unwrap();
            let ExecEvent::Request(handed) = received_events.recv().await.unwrap() else { panic!("a request without a thread goes to the Node") };
            assert_eq!(handed.id, RpcId::Number(28));
            assert_eq!(received_events.recv().await.unwrap(), ExecEvent::Message(refresh));
            client.respond(&json!(28), Err(json!({"code":-32601,"message":"no credentials"})), "refuse").await.unwrap();
            let sent: Value = serde_json::from_str(server.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(sent["id"], 28);
            assert!(sent["error"]["message"].is_string());
            assert!(client.respond(&json!(28), Ok(json!({})), "again").await.is_err(), "a request is answered once");
            assert_eq!(client.snapshot().await["pending_requests"].as_array().unwrap().len(), 1, "another client's approval stays for that client");
            server.close(None).await.unwrap();
            assert_eq!(session.await.unwrap(), "Codex connection closed");
        }).await.expect("mock Codex session must finish");
    }

    #[tokio::test]
    async fn a_thread_another_process_writes_is_read_and_a_new_endpoint_is_followed() {
        timeout(Duration::from_secs(8), async {
            let (first, second) = (local_endpoint("endpoint-a"), local_endpoint("endpoint-b"));
            let (mut listener_a, mut listener_b) = (
                crate::platform::ipc::Listener::bind(&first).await.unwrap(),
                crate::platform::ipc::Listener::bind(&second).await.unwrap(),
            );
            let (endpoint, receiver) = watch::channel(Some(first.path().to_owned()));
            let (events, mut received_events) = event_channel();
            let client = CodexClient::start(receiver, events);
            client.set_observed_threads(vec!["busy".into()]).unwrap();
            let mut server = tokio_tungstenite::accept_async(listener_a.accept().await.unwrap()).await.unwrap();
            let initialize = next(&mut server).await;
            server.send(Message::Text(json!({"id":initialize["id"],"result":{"userAgent":"a"}}).to_string().into())).await.unwrap();
            assert_eq!(next(&mut server).await["method"], "initialized");
            let read = next(&mut server).await;
            server.send(Message::Text(json!({"id":read["id"],"result":{"thread":{"id":"busy","status":{"type":"idle"}}}}).to_string().into())).await.unwrap();
            let resume = next(&mut server).await;
            assert_eq!(resume["method"], "thread/resume");
            server.send(Message::Text(json!({"id":resume["id"],"error":{"code":-32600,"message":"thread busy already has an active writer"}}).to_string().into())).await.unwrap();
            let read = next(&mut server).await;
            server.send(Message::Text(json!({"id":read["id"],"result":{"thread":{"id":"busy","status":{"type":"idle"}}}}).to_string().into())).await.unwrap();
            assert_eq!(next(&mut server).await["method"], "thread/turns/list", "a thread another process writes is read, not resumed again");

            endpoint.send_replace(None);
            while received_events.recv().await.unwrap() != ExecEvent::Disconnected {}
            let rejected = timeout(Duration::from_millis(250), client.request("thread/read", json!({"threadId":"busy","includeTurns":false}))).await.unwrap().unwrap_err();
            assert!(!rejected.uncertain);
            tokio::time::sleep(Duration::from_millis(1100)).await;
            assert!(!std::iter::from_fn(|| received_events.try_recv().ok()).any(|event| event == ExecEvent::Disconnected), "None reports one disconnection and then waits");
            endpoint.send_replace(Some(second.path().to_owned()));
            let mut moved = tokio_tungstenite::accept_async(listener_b.accept().await.unwrap()).await.unwrap();
            assert_eq!(next(&mut moved).await["method"], "initialize", "the client follows the new endpoint");
            assert!(!matches!(timeout(Duration::from_secs(2), server.next()).await.unwrap(), Some(Ok(Message::Text(_)))), "the old connection ends");
            drop((listener_a, listener_b));
        }).await.expect("endpoint test must finish");
    }

    #[tokio::test]
    async fn known_threads_resubscribe_after_disconnect_without_replaying_a_turn() {
        timeout(Duration::from_secs(8), async {
            let socket = local_endpoint("subscribe");
            let mut listener = crate::platform::ipc::Listener::bind(&socket).await.unwrap();
            let (events, mut received_events) = event_channel();
            let client = CodexClient::start(watch::channel(Some(socket.path().to_owned())).1, events);
            client.set_observed_threads(vec!["known".into()]).unwrap();
            let mut sent_turns = 0;
            for connection in 0..3 {
                let stream = listener.accept().await.unwrap();
                let mut server = tokio_tungstenite::accept_async(stream).await.unwrap();
                let initialize: Value = serde_json::from_str(server.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
                assert_eq!(initialize["method"], "initialize");
                server.send(Message::Text(json!({"id":initialize["id"],"result":{"userAgent":"test"}}).to_string().into())).await.unwrap();
                let initialized: Value = serde_json::from_str(server.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
                assert_eq!(initialized["method"], "initialized");
                let read: Value = serde_json::from_str(server.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
                assert_eq!(read["method"], "thread/read");
                let status = if connection == 2 { "notLoaded" } else { "active" };
                server.send(Message::Text(json!({"id":read["id"],"result":{"thread":{"id":"known","status":{"type":status}}}}).to_string().into())).await.unwrap();
                if connection != 2 {
                    let resume: Value = serde_json::from_str(server.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
                    assert_eq!(resume["method"], "thread/resume");
                    assert_eq!(resume["params"], json!({"threadId":"known","excludeTurns":true}));
                    server.send(Message::Text(json!({"id":resume["id"],"result":{"thread":{"id":"known","status":{"type":"active"}}}}).to_string().into())).await.unwrap();
                }
                let turns: Value = serde_json::from_str(server.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
                assert_eq!(turns["method"], "thread/turns/list");
                while let Ok(event) = received_events.try_recv() {
                    assert_ne!(event, ExecEvent::Observed, "observation ends only once every thread was read");
                }
                server.send(Message::Text(json!({"id":turns["id"],"result":{"data":[{"id":"previous-turn","status":"completed","items":[]}]}}).to_string().into())).await.unwrap();
                while received_events.recv().await.unwrap() != ExecEvent::Observed {}
                if connection == 0 {
                    let sender = client.clone();
                    let sending = tokio::spawn(async move {
                        sender.request("turn/start", json!({"threadId":"known","input":[{"type":"text","text":"write once","text_elements":[]}]})).await
                    });
                    let start: Value = serde_json::from_str(server.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
                    assert_eq!(start["method"], "turn/start");
                    sent_turns += 1;
                    server.close(None).await.unwrap();
                    assert!(sending.await.unwrap().unwrap_err().uncertain);
                } else if connection == 1 {
                    let approval = json!({"id":42,"method":"item/commandExecution/requestApproval","params":{"threadId":"known"}});
                    let completed = json!({"method":"turn/completed","params":{"threadId":"known","turn":{"id":"turn","status":"failed","error":{"message":"declined"},"items":[]}}});
                    server.send(Message::Text(approval.to_string().into())).await.unwrap();
                    server.send(Message::Text(completed.to_string().into())).await.unwrap();
                    let mut recovered = Vec::new();
                    while recovered.len() < 2 {
                        if let ExecEvent::Message(event) = received_events.recv().await.unwrap()
                            && (event == approval || event == completed)
                        {
                            recovered.push(event);
                        }
                    }
                    assert_eq!(recovered, vec![approval, completed]);
                    assert!(timeout(Duration::from_millis(200), server.next()).await.is_err(), "the bridge itself answers nothing");
                    client.respond(&json!(42), Ok(json!({"decision":"accept"})), "accept").await.unwrap();
                    let reply: Value = serde_json::from_str(server.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
                    assert_eq!(reply, json!({"id":42,"result":{"decision":"accept"}}), "the Node's answer reaches the App Server");
                    let snapshot = client.snapshot().await;
                    assert!(snapshot["pending_requests"].as_array().unwrap().is_empty());
                    assert_eq!(snapshot["replies"][0]["decision"], "accept");
                    client.set_observed_threads(vec!["known".into(), "known".into()]).unwrap();
                    assert!(timeout(Duration::from_millis(300), server.next()).await.is_err());
                    server.send(Message::Text(json!({"method":"thread/unsubscribed","params":{"threadId":"known"}}).to_string().into())).await.unwrap();
                    let read = next(&mut server).await;
                    assert_eq!(read["method"], "thread/read");
                    server.send(Message::Text(json!({"id":read["id"],"result":{"thread":{"id":"known","status":{"type":"active"}}}}).to_string().into())).await.unwrap();
                    let resume = next(&mut server).await;
                    assert_eq!(resume["method"], "thread/resume");
                    server.send(Message::Text(json!({"id":resume["id"],"result":{"thread":{"id":"known","status":{"type":"active"}}}}).to_string().into())).await.unwrap();
                    let turns = next(&mut server).await;
                    assert_eq!(turns["method"], "thread/turns/list");
                    server.send(Message::Text(json!({"id":turns["id"],"result":{"data":[]}}).to_string().into())).await.unwrap();
                    server.close(None).await.unwrap();
                } else {
                    assert!(timeout(Duration::from_millis(300), server.next()).await.is_err());
                    let snapshot = client.snapshot().await;
                    assert_eq!(snapshot["threads"]["known"]["status"]["type"], "notLoaded");
                    assert_eq!(snapshot["threads"]["known"]["last_turn"]["id"], "previous-turn");
                    server.close(None).await.unwrap();
                }
            }
            assert_eq!(sent_turns, 1);
            drop(client);
            drop(socket);
        }).await.expect("Codex reconnect must restore observation without replaying a mutation");
    }

    #[test]
    fn subscribed_snapshots_leave_periodic_polling_but_fallbacks_keep_reading() {
        let (writer, mut requests) = writer_channel();
        let threads = BTreeSet::from(["known".to_owned()]);
        let mut state = Session {
            ready: true,
            ..Default::default()
        };
        state.subscribed.insert("known".into());
        state.snapshotted.insert("known".into());
        for _ in 0..3 {
            state
                .retry_observation_at
                .insert("known".into(), Instant::now() - Duration::from_secs(1));
            state.observe_threads(&writer, &threads).unwrap();
            assert!(
                requests.try_recv().is_err(),
                "a subscribed initial snapshot is followed by notifications"
            );
        }
        state.snapshotted.clear();
        state.observe_threads(&writer, &threads).unwrap();
        assert!(
            requests.try_recv().is_ok(),
            "a subscription still needs its first snapshot"
        );
        state.resuming.clear();
        state.snapshotted.insert("known".into());
        state.subscribed.clear();
        state.polled.insert("known".into());
        state.observe_threads(&writer, &threads).unwrap();
        assert!(
            requests.try_recv().is_ok(),
            "writer-busy and notLoaded snapshots keep their read-only fallback"
        );
    }

    #[test]
    fn observation_bookkeeping_drops_threads_that_are_no_longer_observed() {
        let (writer, _requests) = writer_channel();
        let mut state = Session {
            ready: true,
            ..Default::default()
        };
        for set in [
            &mut state.subscribed,
            &mut state.snapshotted,
            &mut state.resuming,
            &mut state.polled,
        ] {
            set.insert("stale".into());
        }
        state
            .retry_observation_at
            .insert("stale".into(), Instant::now());
        state.observe_threads(&writer, &BTreeSet::new()).unwrap();
        assert!(state.subscribed.is_empty());
        assert!(state.snapshotted.is_empty());
        assert!(state.resuming.is_empty());
        assert!(state.polled.is_empty());
        assert!(state.retry_observation_at.is_empty());
    }

    #[test]
    fn native_calls_validate_only_the_transport_boundary() {
        assert!(
            validate_request("future/nativeMethod", &json!({"unmodified":[1,true,null]})).is_ok()
        );
        assert!(validate_request("bad\nmethod", &json!({})).is_err());
        assert!(validate_request("thread/read", &json!("x".repeat(1_048_577))).is_err());
        assert!(
            !NativeCall {
                method: "thread/read".into(),
                params: json!({})
            }
            .uncertain()
        );
        assert!(
            NativeCall {
                method: "future/nativeMethod".into(),
                params: json!({})
            }
            .uncertain()
        );
    }

    #[test]
    fn reverse_requests_preserve_id_type_and_resolved_requests_disappear() {
        let mut cache = Cache::default();
        cache.observe_event(&json!({"id":7,"method":"item/commandExecution/requestApproval","params":{"threadId":"t"}}));
        cache.observe_event(
            &json!({"id":"7","method":"item/tool/requestUserInput","params":{"threadId":"t"}}),
        );
        assert_eq!(cache.requests.len(), 2);
        assert_eq!(cache.requests[&RpcId::Number(7)]["id"], 7);
        cache.observe_event(
            &json!({"method":"serverRequest/resolved","params":{"threadId":"t","requestId":7}}),
        );
        assert!(!cache.requests.contains_key(&RpcId::Number(7)));
        assert!(cache.requests.contains_key(&RpcId::String("7".into())));
        assert!(request_id(&json!({"id":7,"result":{}})).is_none());
    }

    #[test]
    fn terminal_thread_cache_entries_are_compacted_and_bounded() {
        let mut cache = Cache::default();
        for index in 0..=THREAD_CACHE_LIMIT {
            let id = format!("thread-{index}");
            cache.observe_event(&json!({
                "method":"thread/status/changed",
                "params":{"threadId":id,"status":{"type":"idle"}}
            }));
        }
        assert!(cache.threads.len() <= THREAD_CACHE_LIMIT);
        cache.observe_event(&json!({
            "method":"item/completed",
            "params":{"threadId":"thread-final","item":{"id":"item","type":"commandExecution","output":"x"}}
        }));
        assert!(!cache.threads["thread-final"].items.is_empty());
        cache.observe_event(&json!({
            "method":"thread/closed",
            "params":{"threadId":"thread-final"}
        }));
        let state = &cache.threads["thread-final"];
        assert_eq!(state.status["type"], "notLoaded");
        assert!(state.items.is_empty());
        assert!(state.hidden.is_empty());
        cache.observe_event(&json!({
            "method":"thread/status/changed",
            "params":{"threadId":"thread-final","status":{"type":"active"}}
        }));
        cache.observe_event(&json!({
            "method":"item/completed",
            "params":{"threadId":"thread-final","item":{"id":"item-2","type":"commandExecution","output":"x"}}
        }));
        cache.observe_thread(&json!({
            "id":"thread-final",
            "status":{"type":"notLoaded"}
        }));
        assert!(cache.threads["thread-final"].items.is_empty());

        cache.observe_event(&json!({
            "method":"thread/status/changed",
            "params":{"threadId":"active-thread","status":{"type":"active"}}
        }));
        assert!(cache.threads.contains_key("active-thread"));
    }

    #[test]
    #[ignore = "manual cache memory comparison workload"]
    fn cache_thread_workload_measurement() {
        let mut cache = Cache::default();
        for id in 0..5000 {
            cache.observe_event(&json!({"method":"thread/started","params":{"thread":{"id":format!("measure-{id}"),"status":{"type":"idle"}}}}));
        }
        let status: Vec<Value> = cache.threads.iter().map(|(id, thread)| json!({"thread_id":id,"name":thread.name,"status":thread.status,"cwd":thread.cwd,"plan":thread.plan,"reasoning":thread.reasoning,"token_usage":thread.token_usage})).collect();
        println!(
            "cache_measurement threads={} status_bytes={}",
            cache.threads.len(),
            serde_json::to_vec(&status).unwrap().len()
        );
        assert!(cache.threads.len() <= THREAD_CACHE_LIMIT);
    }

    #[test]
    fn only_the_app_servers_own_answer_names_a_missing_thread() {
        let error = |message: &str, answered| CodexError {
            uncertain: false,
            answered,
            message: message.into(),
        };
        // `thread/read` and `thread/resume` as Codex 0.167 answers them for a session that is
        // in another Codex folder.
        let read = answered(server_error(
            &json!({"code":-32600,"message":"thread not loaded: 01a1ffff-0000-7000-8000-000000000001"}),
        ));
        assert!(read.missing_thread());
        let resume = answered(server_error(
            &json!({"code":-32600,"message":"no rollout found for thread id 01a1ffff-0000-7000-8000-000000000001"}),
        ));
        assert!(
            !resume.missing_thread(),
            "a thread before its first turn has no rollout either"
        );
        assert!(error("thread not found: fixture", true).missing_thread());
        assert!(!error("authentication required", true).missing_thread());
        assert!(!error("server request rejected", true).missing_thread());
        assert!(!error("thread not found", false).missing_thread());
        let wrapped =
            r#"Codex rejected request: {"code":-32602,"message":"thread not found: fixture"}"#;
        assert!(error(wrapped, true).missing_thread());
        assert!(!error(wrapped, false).missing_thread());
        assert!(
            !error(
                r#"Codex rejected request: {"message":"authentication failed while reading thread not found"}"#,
                true
            )
            .missing_thread()
        );
        assert!(!error("Codex rejected request: not-json", true).missing_thread());
    }

    #[tokio::test]
    async fn only_a_server_error_reply_is_an_answer() {
        let mut state = Session::default();
        let (writer, _reader) = writer_channel();
        let read = |state: &mut Session| {
            let (reply, result) = oneshot::channel();
            state
                .command(
                    &writer,
                    Execute {
                        call: NativeCall {
                            method: "thread/read".into(),
                            params: json!({"threadId":"t"}),
                        },
                        reply,
                    },
                )
                .unwrap();
            result
        };
        let rejected = read(&mut state);
        let (_, pending) = state.pending.drain().next().unwrap();
        state.fail(pending, "thread not found", false);
        let error = rejected.await.unwrap().unwrap_err();
        assert!(error.answered && !error.uncertain);
        let lost = read(&mut state);
        state.disconnect("socket closed");
        let error = lost.await.unwrap().unwrap_err();
        assert!(
            !error.answered && !error.uncertain,
            "a lost read is neither an answer nor a write"
        );
    }

    #[tokio::test]
    async fn disconnect_fails_pending_mutation_as_uncertain_and_clears_live_state() {
        let mut state = Session::default();
        let (writer, _reader) = writer_channel();
        let (reply, result) = oneshot::channel();
        state
            .command(
                &writer,
                Execute {
                    call: NativeCall {
                        method: "turn/interrupt".into(),
                        params: json!({"threadId":"t","turnId":"r"}),
                    },
                    reply,
                },
            )
            .unwrap();
        state.subscribed.insert("t".into());
        state.disconnect("socket closed");
        let lost = result.await.unwrap().unwrap_err();
        assert!(lost.uncertain && !lost.answered);
        assert!(state.pending.is_empty());
        assert!(state.subscribed.is_empty());
        let mut cache = Cache::default();
        cache.observe_event(&json!({"id":1,"method":"approval","params":{"threadId":"t"}}));
        cache.disconnect("socket closed");
        assert!(cache.requests.is_empty());
        assert_eq!(
            cache.snapshot()["threads"]["t"]["status"]["type"],
            "unknown"
        );
    }

    #[test]
    fn live_input_request_recovers_exact_turn_without_reversing_a_terminal() {
        for method in [
            "item/commandExecution/requestApproval",
            "item/tool/requestUserInput",
        ] {
            let mut cache = Cache::default();
            let request = json!({"id":0,"method":method,"params":{"threadId":"t","turnId":"r"}});
            cache.observe_event(&request);
            let snapshot = cache.snapshot();
            assert_eq!(snapshot["threads"]["t"]["status"]["type"], "active");
            assert_eq!(
                snapshot["threads"]["t"]["last_turn"],
                json!({"id":"r","status":"inProgress","error":null})
            );
            assert_eq!(snapshot["pending_requests"], json!([request.clone()]));
            cache.observe_event(&json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"r","status":"interrupted","items":[]}}}));
            cache.observe_event(&request);
            let snapshot = cache.snapshot();
            assert_eq!(snapshot["threads"]["t"]["status"]["type"], "idle");
            assert_eq!(
                snapshot["threads"]["t"]["last_turn"]["status"],
                "interrupted"
            );
        }
        let mut cache = Cache::default();
        cache.observe_event(&json!({"method":"item/commandExecution/requestApproval","params":{"threadId":"t","turnId":"r"}}));
        assert!(cache.snapshot()["threads"]["t"]["last_turn"].is_null());
    }

    #[test]
    fn completed_turn_keeps_failed_status_and_final_text() {
        let mut cache = Cache::default();
        cache.observe_event(&json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"r","status":"failed","error":{"message":"blocked"},"items":[{"type":"agentMessage","phase":"commentary","text":"working"},{"type":"agentMessage","phase":"final_answer","text":"Needs credentials"}]}}}));
        let snapshot = cache.snapshot();
        assert_eq!(snapshot["threads"]["t"]["last_turn"]["status"], "failed");
        assert_eq!(
            snapshot["threads"]["t"]["last_assistant"],
            "Needs credentials"
        );
        assert_eq!(snapshot["threads"]["t"]["status"]["type"], "idle");
    }

    #[test]
    fn notifications_fill_the_observed_state_and_sanitize_hides_execution() {
        let mut cache = Cache::default();
        for (method, params) in [
            (
                "turn/started",
                json!({"threadId":"t","turn":{"id":"r","status":"inProgress","items":[]}}),
            ),
            (
                "thread/name/updated",
                json!({"threadId":"t","threadName":"fix login"}),
            ),
            (
                "thread/tokenUsage/updated",
                json!({"threadId":"t","turnId":"r","tokenUsage":{"total":{"totalTokens":42}}}),
            ),
            (
                "turn/plan/updated",
                json!({"threadId":"t","turnId":"r","explanation":null,"plan":[{"step":"read","status":"completed"}]}),
            ),
            (
                "item/reasoning/summaryTextDelta",
                json!({"threadId":"t","turnId":"r","itemId":"z","summaryIndex":0,"delta":"thinking"}),
            ),
            (
                "item/started",
                json!({"threadId":"t","turnId":"r","item":{"id":"c","type":"commandExecution","status":"inProgress","command":"cat secret"}}),
            ),
            (
                "item/commandExecution/outputDelta",
                json!({"threadId":"t","turnId":"r","itemId":"c","delta":"output"}),
            ),
            (
                "turn/diff/updated",
                json!({"threadId":"t","turnId":"r","diff":"+x"}),
            ),
            (
                "account/rateLimits/updated",
                json!({"rateLimits":{"primary":{"usedPercent":10}}}),
            ),
            (
                "account/updated",
                json!({"authMode":"chatgpt","planType":"pro"}),
            ),
            (
                "mcpServer/startupStatus/updated",
                json!({"name":"docs","status":"ready","threadId":null}),
            ),
            ("warning", json!({"message":"slow","threadId":null})),
            ("thread/realtime/started", json!({"threadId":"t"})),
        ] {
            cache.observe_event(&json!({"method":method,"params":params}));
        }
        let mut snapshot = cache.snapshot();
        let thread = &snapshot["threads"]["t"];
        assert_eq!(thread["name"], "fix login");
        assert_eq!(thread["token_usage"]["total"]["totalTokens"], 42);
        assert_eq!(thread["plan"]["steps"][0]["step"], "read");
        assert_eq!(thread["reasoning"][0], "thinking");
        assert_eq!(thread["hidden"]["diff"], "+x");
        assert_eq!(thread["hidden"]["output:c"], "output");
        assert!(thread["events"]["thread/realtime/started"].is_object());
        assert_eq!(snapshot["rate_limits"]["primary"]["usedPercent"], 10);
        assert_eq!(snapshot["account"]["planType"], "pro");
        assert_eq!(snapshot["mcp"]["docs"]["status"], "ready");
        assert_eq!(snapshot["warnings"][0]["params"]["message"], "slow");
        methods::sanitize(&mut snapshot);
        let text = snapshot.to_string();
        assert!(!text.contains("cat secret") && !text.contains("output") && !text.contains("+x"));
        assert_eq!(
            snapshot["threads"]["t"]["items"]["c"],
            json!({"id":"c","type":"commandExecution","status":"inProgress"})
        );
    }

    #[test]
    fn command_output_cache_has_a_key_bound() {
        let mut cache = Cache::default();
        for index in 0..(HIDDEN_LIMIT + 50) {
            cache.observe_event(&json!({
                "method":"item/commandExecution/outputDelta",
                "params":{"threadId":"t","itemId":format!("item-{index}"),"delta":"x"}
            }));
        }
        assert!(cache.threads["t"].hidden.len() <= HIDDEN_LIMIT);
        assert_eq!(cache.threads["t"].hidden["output:item-0"], "x");
        assert!(!cache.threads["t"].hidden.contains_key("output:item-249"));
        for index in 0..=ITEM_LIMIT {
            cache.observe_event(&json!({
                "method":"item/started",
                "params":{"threadId":"t","item":{"id":format!("item-extra-{index}"),"type":"commandExecution"}}
            }));
        }
        assert!(cache.threads["t"].hidden.len() <= HIDDEN_LIMIT);
    }

    #[test]
    fn active_thread_cache_has_a_hard_bound() {
        let mut cache = Cache::default();
        for index in 0..(THREAD_CACHE_LIMIT + 50) {
            cache.observe_event(&json!({
                "method":"thread/status/changed",
                "params":{"threadId":format!("active-{index}"),"status":{"type":"active"}}
            }));
        }
        assert_eq!(cache.threads.len(), THREAD_CACHE_LIMIT);
    }

    #[test]
    fn unknown_global_events_have_a_key_bound() {
        let mut cache = Cache::default();
        for index in 0..(HIDDEN_LIMIT + 50) {
            cache.observe_event(&json!({
                "method":format!("future/event/{index}"),
                "params":{"value":"x"}
            }));
        }
        assert_eq!(cache.events.len(), HIDDEN_LIMIT);
    }

    async fn next(server: &mut WebSocketStream<LocalStream>) -> Value {
        serde_json::from_str(server.next().await.unwrap().unwrap().to_text().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn direct_session_leaves_requests_and_returns_its_result() {
        timeout(Duration::from_secs(5), async {
            let socket = local_endpoint("direct");
            let mut listener = crate::platform::ipc::Listener::bind(&socket).await.unwrap();
            let server = tokio::spawn(async move {
                let stream = listener.accept().await.unwrap();
                let mut server = tokio_tungstenite::accept_async(stream).await.unwrap();
                let initialize = next(&mut server).await;
                assert_eq!(initialize["params"]["clientInfo"]["title"], "Vibeface Agent CLI");
                server.send(Message::Text(json!({"id":initialize["id"],"result":{}}).to_string().into())).await.unwrap();
                assert_eq!(next(&mut server).await["method"], "initialized");
                let start = next(&mut server).await;
                assert_eq!(start["params"]["clientUserMessageId"], "work-1");
                server.send(Message::Text(json!({"id":5,"method":"item/fileChange/requestApproval","params":{"threadId":"t"}}).to_string().into())).await.unwrap();
                server.send(Message::Text(json!({"id":start["id"],"result":{"turn":{"id":"r"}}}).to_string().into())).await.unwrap();
            });
            let mut session = DirectSession::connect(socket.path()).await.unwrap();
            let reply = session.request("turn/start", json!({"threadId":"t","clientUserMessageId":"work-1","input":[]})).await.unwrap();
            assert_eq!(reply["turn"]["id"], "r");
            server.await.unwrap();
            let error = session.request("turn/start", json!({})).await.unwrap_err();
            assert!(error.uncertain, "a lost write reply is an unknown result");
            drop(socket);
        }).await.expect("direct session must finish");
    }

    #[tokio::test]
    async fn send_steers_an_active_turn_and_never_sends_twice() {
        timeout(Duration::from_secs(5), async {
            let socket = local_endpoint("send");
            let mut listener = crate::platform::ipc::Listener::bind(&socket).await.unwrap();
            let server = tokio::spawn(async move {
                let mut sent = 0;
                for connection in 0..2 {
                    let stream = listener.accept().await.unwrap();
                    let mut server = tokio_tungstenite::accept_async(stream).await.unwrap();
                    let initialize = next(&mut server).await;
                    server.send(Message::Text(json!({"id":initialize["id"],"result":{}}).to_string().into())).await.unwrap();
                    next(&mut server).await;
                    let message = json!({"type":"userMessage","clientId":"d1","content":[]});
                    let items = if connection == 0 { json!([]) } else { json!([message]) };
                    let resume = next(&mut server).await;
                    assert_eq!(resume["method"], "thread/resume");
                    server.send(Message::Text(json!({"id":resume["id"],"result":{"thread":{"id":"t","status":{"type":"active"},
                        "turns":[{"id":"r1","status":"inProgress","items":items}]}}}).to_string().into())).await.unwrap();
                    if connection == 1 {
                        continue;
                    }
                    let steer = next(&mut server).await;
                    assert_eq!((steer["method"].as_str(), steer["params"]["expectedTurnId"].as_str(), steer["params"]["clientUserMessageId"].as_str()), (Some("turn/steer"), Some("r1"), Some("d1")));
                    sent += 1;
                    server.send(Message::Text(json!({"id":steer["id"],"result":{"turnId":"r1"}}).to_string().into())).await.unwrap();
                    let read = next(&mut server).await;
                    assert_eq!(read["method"], "thread/read");
                    server.send(Message::Text(json!({"id":read["id"],"result":{"thread":{"id":"t","turns":[{"id":"r1","items":[message]}]}}}).to_string().into())).await.unwrap();
                }
                sent
            });
            let outgoing = Outgoing { thread_id: "t".into(), text: "use plan B".into(), client_id: "d1".into(), expected_turn_id:Some("r1".into()), ..Default::default() };
            for _ in 0..2 {
                let mut session = DirectSession::connect(socket.path()).await.unwrap();
                assert_eq!(session.send(&outgoing).await, StartReport::Turn { turn_id: "r1".into() });
                session.close().await;
            }
            assert_eq!(server.await.unwrap(), 1, "a repeated send only reads back");
            drop(socket);
        }).await.expect("send must finish");
    }

    #[tokio::test]
    async fn a_shared_turn_permit_never_starts_a_replacement_turn() {
        timeout(Duration::from_secs(5), async {
            for scenario in ["stale", "rejected", "lost", "wrong-turn"] {
                let socket = local_endpoint(&format!("permit-{scenario}"));
                let mut listener = crate::platform::ipc::Listener::bind(&socket).await.unwrap();
                let server = tokio::spawn(async move {
                    let stream = listener.accept().await.unwrap();
                    let mut server = tokio_tungstenite::accept_async(stream).await.unwrap();
                    let mut methods = Vec::new();
                    while let Some(Ok(Message::Text(text))) = server.next().await {
                        let request: Value = serde_json::from_str(&text).unwrap();
                        let Some(method) = request["method"].as_str() else { continue; };
                        if request.get("id").is_none() { continue; }
                        methods.push(method.to_owned());
                        let result = match method {
                            "thread/resume" => json!({"thread":{"id":"t","status":{"type":"active"},"turns":[{
                                "id":if matches!(scenario,"stale"|"wrong-turn") {"r2"} else {"r1"},"status":"inProgress",
                                "items":if scenario == "wrong-turn" { json!([{"type":"userMessage","clientId":"d1"}]) } else { json!([]) }
                            }]}}),
                            "turn/steer" => {
                                assert_eq!(request["params"]["expectedTurnId"], "r1");
                                if scenario == "lost" { server.close(None).await.unwrap(); break; }
                                server.send(Message::Text(json!({"id":request["id"],"error":{"code":-32600,"message":"turn already ended"}}).to_string().into())).await.unwrap();
                                continue;
                            }
                            "turn/start" => panic!("a shared permit must never start a turn"),
                            _ => json!({}),
                        };
                        server.send(Message::Text(json!({"id":request["id"],"result":result}).to_string().into())).await.unwrap();
                    }
                    methods
                });
                let mut session = DirectSession::connect(socket.path()).await.unwrap();
                let report = session.send(&Outgoing { thread_id:"t".into(), text:"supplement".into(), client_id:"d1".into(), expected_turn_id:Some("r1".into()), ..Default::default() }).await;
                assert!(if matches!(scenario,"lost"|"wrong-turn") { matches!(report,StartReport::Unknown { .. }) } else { matches!(report,StartReport::Rejected(_)) }, "{scenario}: {report:?}");
                session.close().await;
                let methods = server.await.unwrap();
                assert_eq!(methods.iter().filter(|method| method.as_str()=="turn/steer").count(), usize::from(matches!(scenario,"rejected"|"lost")));
                assert!(!methods.iter().any(|method| method=="turn/start"));
                drop(socket);
            }
        }).await.expect("shared permit checks must finish");
    }

    #[tokio::test]
    async fn dispatch_to_a_new_thread_delivers_the_first_turn() {
        timeout(Duration::from_secs(5), async {
            let socket = local_endpoint("fresh");
            let mut listener = crate::platform::ipc::Listener::bind(&socket).await.unwrap();
            let server = tokio::spawn(async move {
                let mut turns: HashMap<String, Vec<Value>> = HashMap::new();
                loop {
                    let stream = listener.accept().await.unwrap();
                    let mut server = tokio_tungstenite::accept_async(stream).await.unwrap();
                    while let Some(Ok(Message::Text(text))) = server.next().await {
                        let request: Value = serde_json::from_str(&text).unwrap();
                        let Some(method) = request["method"].as_str().map(str::to_owned) else { continue };
                        if request.get("id").is_none() { continue }
                        let thread = request["params"]["threadId"].as_str().unwrap_or_default().to_owned();
                        let reply = match method.as_str() {
                            "thread/start" => {
                                let id = format!("fresh-{}", turns.len());
                                turns.insert(id.clone(), Vec::new());
                                json!({"result":{"thread":{"id":id,"status":{"type":"idle"},"turns":[]}}})
                            }
                            "thread/resume" if turns[&thread].is_empty() =>
                                json!({"error":{"code":-32600,"message":format!("no rollout found for thread id {thread}")}}),
                            "turn/start" => {
                                let turn = json!({"id":format!("turn-{thread}"),"status":"inProgress",
                                    "items":[{"type":"userMessage","clientId":request["params"]["clientUserMessageId"]}]});
                                turns.get_mut(&thread).unwrap().push(turn.clone());
                                json!({"result":{"turn":turn}})
                            }
                            "thread/read" | "thread/resume" =>
                                json!({"result":{"thread":{"id":thread,"status":{"type":"idle"},"turns":turns[&thread]}}}),
                            _ => json!({"result":{}}),
                        };
                        let mut reply = reply;
                        reply["id"] = request["id"].clone();
                        server.send(Message::Text(reply.to_string().into())).await.unwrap();
                    }
                }
            });
            let mut session = DirectSession::connect(socket.path()).await.unwrap();
            let started = session.request("thread/start", json!({"cwd":"/project","approvalPolicy":"never","sandbox":"danger-full-access"})).await.unwrap();
            let thread = started["thread"]["id"].as_str().unwrap().to_owned();
            let outgoing = Outgoing { thread_id: thread, text: "do the work".into(), client_id: "w1".into(), start_only: true, full_access: true, ..Default::default() };
            assert_eq!(session.send(&outgoing).await, StartReport::Turn { turn_id: "turn-fresh-0".into() },
                "the thread this session started gets its first turn");
            assert!(session.started.is_empty(), "the first turn releases the temporary thread marker");
            let started = session.request("thread/start", json!({"cwd":"/project"})).await.unwrap();
            let thread = started["thread"]["id"].as_str().unwrap().to_owned();
            let rejected = session.send(&Outgoing {
                thread_id: thread,
                expected_turn_id: Some("expired".into()),
                client_id: "expired-permit".into(),
                text: "do not start".into(),
                ..Default::default()
            }).await;
            assert!(matches!(rejected, StartReport::Rejected(_)));
            assert!(session.started.is_empty(), "a rejected permit releases the temporary thread marker");
            session.close().await;

            let mut session = DirectSession::connect(socket.path()).await.unwrap();
            session.request("thread/start", json!({"cwd":"/project"})).await.unwrap();
            session.close().await;
            let mut session = DirectSession::connect(socket.path()).await.unwrap();
            let outgoing = Outgoing { thread_id: "fresh-1".into(), text: "hello".into(), client_id: "m1".into(), ..Default::default() };
            assert_eq!(session.send(&outgoing).await, StartReport::Turn { turn_id: "turn-fresh-1".into() },
                "a thread started elsewhere without a rollout yet still gets its first turn");
            session.close().await;
            server.abort();
            drop(socket);
        }).await.expect("send must finish");
    }
}
