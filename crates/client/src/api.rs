pub use crate::outbox::{OperationSnapshot, OperationState};
use crate::replay::{Replay, ReplayState};
use crate::{
    ClientKey, Connection, Endpoint,
    outbox::{InputExtras, Operation, Outbox, Reconciliation},
    wire::*,
    write_gate::{AtomicWriteGate, WriteGate, WriteGateGeneration, WriteGates},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use tokio::sync::{Semaphore, broadcast, watch};
use vibeface_protocol::amount::Amount;
pub use vibeface_protocol::delivery::{
    DeliveryAcceptance, DeliveryAction, DeliveryBudgetFlush, DeliveryFlushIntent, DeliveryMode,
    DeliveryPrepare, DeliveryRead, DeliveryWireAction,
};
use vibeface_protocol::empty_operation;

struct ClaimGuard {
    outbox: Arc<Mutex<Outbox>>,
    id: String,
    armed: bool,
}

impl ClaimGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ClaimGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let result = self
            .outbox
            .lock()
            .map_err(|_| anyhow::anyhow!("outbox lock poisoned"))
            .and_then(|mut db| db.release_claim(&self.id));
        if let Err(error) = result {
            eprintln!("client claim release failed for {}: {error}", self.id);
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReadRequest {
    ConversationHistory(vibeface_protocol::history::HistoryRequest),
    #[serde(deserialize_with = "empty_operation")]
    WriteState,
    #[serde(deserialize_with = "empty_operation")]
    Home,
    Conversation {
        conversation_id: String,
    },
    #[serde(deserialize_with = "empty_operation")]
    Workspace,
    WorkspaceHistory {
        channel_id: Option<String>,
        task_id: Option<String>,
        cursor: Option<String>,
        limit: usize,
    },
    MessageSearch(vibeface_protocol::message_search::MessageSearchRequest),
    #[serde(deserialize_with = "empty_operation")]
    Nodes,
    #[serde(deserialize_with = "empty_operation")]
    NodeSettings,
    #[serde(deserialize_with = "empty_operation")]
    Logs,
    LogsFiltered(LogFilter),
    #[serde(deserialize_with = "empty_operation")]
    Diagnostics,
    DiagnosticsFiltered {
        since_ms: Option<i64>,
        until_ms: Option<i64>,
    },
    #[serde(deserialize_with = "empty_operation")]
    OpenWorks,
    #[serde(deserialize_with = "empty_operation")]
    SessionDigests,
    #[serde(deserialize_with = "empty_operation")]
    ShareLink,
    #[serde(deserialize_with = "empty_operation")]
    TestCodexAppServer,
    #[serde(deserialize_with = "empty_operation")]
    Questions,
    #[serde(deserialize_with = "empty_operation")]
    Notifications,
    NotificationRecord {
        notification_id: String,
        conversation_id: String,
        target: InputTarget,
    },
    #[serde(deserialize_with = "empty_operation")]
    RelaySettings,
    #[serde(deserialize_with = "empty_operation")]
    TriageSettings,
    #[serde(deserialize_with = "empty_operation")]
    McpTokens,
    ProviderModels {
        provider: Provider,
    },
    ProviderProbe {
        provider: Provider,
    },
    Memory {
        conversation_id: String,
        memory_id: String,
    },
    Work {
        conversation_id: String,
        work_id: String,
    },
    Context {
        conversation_id: String,
        target: InputTarget,
    },
    Artifact {
        conversation_id: String,
        blob_hash: String,
        offset: u64,
        limit: u64,
    },
    ArtifactBytes {
        conversation_id: String,
        blob_hash: String,
        offset: u64,
    },
    Delivery(DeliveryRead),
}

/// Validates the precise notification read returned by the Node.
/// The response is kept as JSON so platform clients can decode their own record views.
pub fn parse_notification_record(
    value: Value,
    expected_notification_id: &str,
    expected_conversation_id: &str,
    expected_target: &InputTarget,
) -> Result<Value> {
    let expected_target = serde_json::to_value(expected_target)?;
    let notifications = value
        .get("notifications")
        .and_then(Value::as_array)
        .context("notification response has no notifications")?;
    let notification = notifications
        .iter()
        .find(|item| {
            item.get("notification_id").and_then(Value::as_str) == Some(expected_notification_id)
                && item.get("conversation_id").and_then(Value::as_str)
                    == Some(expected_conversation_id)
        })
        .context("original notification is not available")?;
    ensure!(
        notification.get("target") == Some(&expected_target),
        "original notification target changed"
    );
    let record = value
        .get("record")
        .context("notification record is missing")?;
    match record.get("kind").and_then(Value::as_str) {
        Some("question") => {
            let question = record
                .get("question")
                .context("notification question is missing")?;
            ensure!(
                question.get("conversation_id").and_then(Value::as_str)
                    == Some(expected_conversation_id),
                "original question belongs to another conversation"
            );
            ensure!(
                question.get("target") == Some(&expected_target),
                "original question target changed"
            );
            let question_id = question
                .get("question_id")
                .and_then(Value::as_str)
                .context("original question ID is missing")?;
            ensure!(
                question.get("text").and_then(Value::as_str).is_some(),
                "original question text is missing"
            );
            ensure!(
                question
                    .get("created_at_ms")
                    .and_then(Value::as_i64)
                    .is_some_and(|value| value >= 0),
                "original question timestamp is invalid"
            );
            ensure!(
                question.get("choices").and_then(Value::as_array).is_some(),
                "original question choices are missing"
            );
            ensure!(
                notification.get("focus").and_then(Value::as_str)
                    == Some(&format!("question:{question_id}")),
                "original question focus changed"
            );
        }
        Some("message") => {
            let message = record
                .get("message")
                .context("notification message is missing")?;
            let message_id = message
                .get("message_id")
                .and_then(Value::as_str)
                .context("original message ID is missing")?;
            ensure!(
                message.get("role").and_then(Value::as_str).is_some(),
                "original message role is missing"
            );
            ensure!(
                message.get("text").and_then(Value::as_str).is_some(),
                "original message text is missing"
            );
            ensure!(
                message.get("event_hash").and_then(Value::as_str).is_some(),
                "original message event hash is missing"
            );
            ensure!(
                message
                    .get("created_at_ms")
                    .and_then(Value::as_i64)
                    .is_some_and(|value| value >= 0),
                "original message timestamp is invalid"
            );
            ensure!(
                record.get("target") == Some(&expected_target),
                "original message target changed"
            );
            ensure!(
                notification.get("focus").and_then(Value::as_str) == Some(message_id),
                "original message focus changed"
            );
        }
        _ => bail!("original notification record is unavailable"),
    }
    Ok(record.clone())
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogSource {
    Node,
    Web,
    Agent,
    Cli,
    Codex,
    Cursor,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogFilter {
    pub since_ms: Option<i64>,
    pub until_ms: Option<i64>,
    pub level: Option<LogLevel>,
    pub sources: Vec<LogSource>,
    pub conversation_id: Option<String>,
    pub work_id: Option<String>,
    pub text: Option<String>,
    pub limit: Option<usize>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientAuthority {
    Membership { can_manage: bool },
    LocalSession,
    PrivateDataOnly { reason: OfflineBlockReason },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfflineBlockReason {
    Revoked,
    Forked,
    NotEnrolled,
    NotMember,
    NodeRemoved,
}
/// Keep the native SDK variant order: index-based serializers observe it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Codex,
    Claude,
    Cursor,
    Opencode,
    Pi,
    Antigravity,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryVersion {
    pub revision: String,
    pub control_revision: u32,
    pub source_event_hash: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryBase {
    pub epoch: u32,
    pub version: Option<MemoryVersion>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotProject {
    pub target_node: String,
    pub cwd: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagerSettings {
    pub provider: Provider,
    pub workspace: PathBuf,
    pub model: String,
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub backup: BackupPolicy,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupPolicy {
    pub automatic: bool,
    pub candidates: Vec<BackupModel>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupModel {
    pub provider: Provider,
    pub model: String,
    pub reasoning_effort: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppServerMode {
    Spawn,
    System,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppServer {
    pub mode: AppServerMode,
    pub socket: Option<PathBuf>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outlet {
    Record,
    Both,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectOutlet {
    pub prefix: String,
    pub outlet: Outlet,
}
#[derive(Clone, Default)]
pub enum SecretChange {
    #[default]
    Keep,
    Set(String),
    Clear,
}
impl SecretChange {
    fn is_keep(&self) -> bool {
        matches!(self, Self::Keep)
    }
}
impl Serialize for SecretChange {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Set(value) => serializer.serialize_str(value),
            Self::Clear => serializer.serialize_none(),
            Self::Keep => Err(serde::ser::Error::custom("omit a kept secret field")),
        }
    }
}
impl<'de> Deserialize<'de> for SecretChange {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        Ok(match Option::<String>::deserialize(deserializer)? {
            Some(value) => Self::Set(value),
            None => Self::Clear,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpencodeProtocol {
    OpenaiCompatible,
    Anthropic,
    Openai,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpencodeEndpoint {
    pub protocol: OpencodeProtocol,
    pub base_url: String,
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "SecretChange::is_keep")]
    pub api_key: SecretChange,
}
#[derive(Clone, Default)]
pub enum OpencodeEndpointChange {
    #[default]
    Keep,
    Clear,
    Set(OpencodeEndpoint),
}
impl OpencodeEndpointChange {
    fn is_keep(&self) -> bool {
        matches!(self, Self::Keep)
    }
}
impl Serialize for OpencodeEndpointChange {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Set(value) => value.serialize(serializer),
            Self::Clear => serializer.serialize_none(),
            Self::Keep => Err(serde::ser::Error::custom("omit a kept endpoint field")),
        }
    }
}
impl<'de> Deserialize<'de> for OpencodeEndpointChange {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        Ok(
            match Option::<OpencodeEndpoint>::deserialize(deserializer)? {
                Some(value) => Self::Set(value),
                None => Self::Clear,
            },
        )
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnansweredAction {
    Reply,
    Dismiss,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriageSettings {
    pub default_outlet: Outlet,
    pub projects: Vec<ProjectOutlet>,
    pub webhook_url: Option<String>,
    pub scan_codex_sessions: bool,
    pub codex_sessions: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "SecretChange::is_keep")]
    pub webhook_secret: SecretChange,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outline {
    Round,
    Squircle,
    Drop,
    Bean,
    Cloud,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Eyes {
    Dot,
    Pill,
    Oval,
    Wide,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Avatar {
    pub outline: Outline,
    pub eyes: Eyes,
    pub hue: u16,
}
/// A secret returned only to the explicit credential-copy flow, never a read or operation snapshot.
pub struct DecisionToken {
    pub token_id: String,
    token: zeroize::Zeroizing<String>,
}
impl DecisionToken {
    pub fn expose(&self) -> &str {
        self.token.as_str()
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeSettings {
    pub roots: Vec<PathBuf>,
    pub manager: Option<ManagerSettings>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderSettings {
    pub provider: Provider,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bin: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_server: Option<AppServer>,
    #[serde(default, skip_serializing_if = "OpencodeEndpointChange::is_keep")]
    pub opencode_endpoint: OpencodeEndpointChange,
    pub connect_local: bool,
    pub env: BTreeMap<String, Option<String>>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct DeliveryReadyWindow {
    pub order_id: String,
    pub index: u16,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeliveryBudgetBatch {
    pub budget_id: String,
    pub payer: String,
    pub payee: String,
    pub provider_peer: String,
    pub asset: String,
    pub ready_windows: Vec<DeliveryReadyWindow>,
}
/// A flush intent commits the original budget terms and exact one or two ready windows.
pub fn delivery_flush_batch_id(batch: &DeliveryBudgetBatch) -> Result<String> {
    let batch = canonical_budget_batch(batch.clone())?;
    ensure!(
        (1..=2).contains(&batch.ready_windows.len()),
        "a flush requires one or two original ready windows"
    );
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(&(
        "vibeface:delivery-flush:v1",
        batch,
    ))?)))
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolveOutcome {
    Completed,
    Interrupted,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Input {
        conversation_id: String,
        input: InputRequest,
    },
    Workspace {
        command: WorkspaceCommand,
    },
    Memory {
        conversation_id: String,
        memory_id: String,
        base: MemoryBase,
        after: Option<String>,
    },
    Schedule {
        conversation_id: String,
        schedule_id: String,
        action: ScheduleAction,
    },
    SetOwner {
        conversation_id: String,
        scheduler_node: String,
        epoch: u64,
    },
    DismissWork {
        conversation_id: String,
        work_id: String,
    },
    DismissQuestion {
        conversation_id: String,
        question_id: String,
    },
    Unanswered {
        conversation_id: String,
        message_ids: Vec<String>,
        action: UnansweredAction,
    },
    LocalAccess {
        enabled: bool,
    },
    StopReply {
        conversation_id: String,
        trigger: String,
    },
    StopWork {
        conversation_id: String,
        work_id: String,
    },
    Answer {
        conversation_id: String,
        question_id: String,
        text: String,
    },
    CreateBot {
        bot_id: String,
        conversation_id: String,
        name: String,
        instructions: String,
        scheduler_node: String,
        project: Option<BotProject>,
    },
    DeleteBot {
        conversation_id: String,
    },
    SetPrimaryBot {
        conversation_id: String,
    },
    SetBotProject {
        conversation_id: String,
        project: Option<BotProject>,
    },
    SetBotAvatar {
        conversation_id: String,
        version: Option<String>,
        avatar: Option<Avatar>,
    },
    NodeSettings(NodeSettings),
    ProviderSettings(ProviderSettings),
    Triage(TriageSettings),
    Relay {
        volunteer: bool,
        listen: Option<String>,
        url: Option<String>,
        rate: Option<std::num::NonZeroU32>,
        max_clients: Option<std::num::NonZeroUsize>,
        max_clients_per_ip: Option<std::num::NonZeroUsize>,
    },
    CreateDecisionToken {
        label: String,
    },
    RevokeDecisionToken {
        token_id: String,
    },
    CreateMcpToken {
        label: String,
    },
    RevokeMcpToken {
        token_id: String,
    },
    DispatchWork {
        conversation_id: String,
        call_ref: String,
        title: String,
        prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_node: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<Provider>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        continues: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        isolation: Option<String>,
    },
    #[serde(deserialize_with = "empty_operation")]
    TestWebhook,
    #[serde(deserialize_with = "empty_operation")]
    ConfirmWritable,
    AckNotification {
        conversation_id: String,
        notification_id: String,
    },
    ResolveCheck {
        conversation_id: String,
        check_id: String,
        work_id: Option<String>,
        outcome: Option<ResolveOutcome>,
        note: String,
    },
    Delivery(DeliveryAction),
}
#[derive(Clone, Debug)]
pub struct ClientEvent {
    pub generation: String,
    pub network_id: String,
    pub payload: Value,
}

mod policy;
use policy::ActionPolicy;
pub mod input;
mod reader;
pub use input::{
    InputDelivery, InputReceipt, InputReceiptStage, InputRejectionCode, PendingInput,
    parse_input_receipt,
};
pub use reader::ClientReader;
#[cfg(test)]
mod policy_tests;
#[cfg(test)]
mod typed_tests;

async fn read_connection(connection: &Connection, request: ReadRequest) -> Result<Value> {
    let (rpc, method, mut params) = request.wire();
    if rpc {
        params["method"] = json!(method);
        connection.call("rpc", params).await
    } else {
        connection.call(method, params).await
    }
}

fn decode_workspace_state(value: Value) -> Result<vibeface_protocol::workspace::WorkspaceState> {
    serde_json::from_value(value).context("invalid workspace_state response")
}

async fn subscribe_connection(
    connection: &Connection,
    network: &str,
    replay_state: Arc<ReplayState>,
    events: broadcast::Sender<ClientEvent>,
    attempt: crate::replay::ReplayAttempt,
) -> Result<(
    broadcast::Sender<ClientEvent>,
    String,
    crate::replay::ReplayAttempt,
    Replay,
    Value,
)> {
    let generation_name = uuid::Uuid::new_v4().to_string();
    let mut pushes = connection.subscribe();
    let updates = events.clone();
    let token = generation_name.clone();
    let event_network = network.to_owned();
    let push_replay = replay_state.clone();
    let push_attempt = attempt.clone();
    tokio::spawn(async move {
        loop {
            let payload = match pushes.recv().await {
                Ok(value) => value,
                Err(broadcast::error::RecvError::Lagged(_)) => json!({"type":"resync_required"}),
                Err(broadcast::error::RecvError::Closed) => {
                    let _ = updates.send(ClientEvent {
                        generation: token.clone(),
                        network_id: event_network.clone(),
                        payload: json!({"type":"disconnected"}),
                    });
                    break;
                }
            };
            push_replay.push(&push_attempt, &payload);
            let disconnected = payload["type"] == "disconnected";
            let _ = updates.send(ClientEvent {
                generation: token.clone(),
                network_id: event_network.clone(),
                payload,
            });
            if disconnected {
                break;
            }
        }
    });
    let answer = connection.call("subscribe", replay_state.params()).await?;
    let replay = Replay::parse(&answer["replay"]);
    Ok((events, generation_name, attempt, replay, answer))
}

#[derive(Debug)]
struct Revoked;
impl std::fmt::Display for Revoked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("client or target Node was revoked")
    }
}
impl std::error::Error for Revoked {}

struct AuthenticatedSession {
    connection: Connection,
    authority: ClientAuthority,
    proof: crate::profile::CachedProfile,
}
struct ReadStorageJob {
    outbox: Option<Arc<Mutex<Outbox>>>,
    pending: watch::Sender<usize>,
}

impl ReadStorageJob {
    fn register(pending: watch::Sender<usize>, outbox: Arc<Mutex<Outbox>>) -> Self {
        pending.send_modify(|count| *count += 1);
        Self {
            outbox: Some(outbox),
            pending,
        }
    }

    fn invalidate_profile(&self, target: &str) -> Result<()> {
        let store = self
            .outbox
            .as_ref()
            .expect("read storage job owns its outbox until drop")
            .lock()
            .map_err(|_| anyhow::anyhow!("outbox lock poisoned"))?;
        store.invalidate_profile(target)
    }

    fn cache_profile(
        &self,
        proof: &crate::profile::CachedProfile,
        gate: &AtomicWriteGate,
    ) -> Result<()> {
        let store = self
            .outbox
            .as_ref()
            .expect("read storage job owns its outbox until drop")
            .lock()
            .map_err(|_| anyhow::anyhow!("outbox lock poisoned"))?;
        let mut proof = proof.clone();
        gate.persist(|observed| {
            proof.write_gate = observed;
            store.cache_profile(&proof)
        })
    }

    fn cache_write_gate(&self, target: &str, gate: &AtomicWriteGate) -> Result<()> {
        let store = self
            .outbox
            .as_ref()
            .expect("read storage job owns its outbox until drop")
            .lock()
            .map_err(|_| anyhow::anyhow!("outbox lock poisoned"))?;
        gate.persist(|observed| store.cache_write_gate(target, observed))
    }
}

impl Drop for ReadStorageJob {
    fn drop(&mut self) {
        // The storage method has released its mutex guard before this job can drop.
        drop(self.outbox.take());
        self.pending.send_modify(|count| *count -= 1);
    }
}

/// Lives exactly as long as the shared outbox generations, never across identities.
struct ClientGenerations {
    read_storage: watch::Sender<usize>,
    write_gates: WriteGates,
}
impl Default for ClientGenerations {
    fn default() -> Self {
        Self {
            read_storage: watch::channel(0).0,
            write_gates: WriteGates::default(),
        }
    }
}

#[derive(Clone)]
pub struct Client {
    key: Arc<ClientKey>,
    connection: Connection,
    target: String,
    network: String,
    authority: ClientAuthority,
    offline: bool,
    endpoint: Endpoint,
    outbox: Arc<Mutex<Outbox>>,
    generations: Arc<ClientGenerations>,
    events: broadcast::Sender<ClientEvent>,
    initial_events: Arc<Mutex<Option<broadcast::Receiver<ClientEvent>>>>,
    replay: Arc<ReplayState>,
    generation: String,
    writes: Arc<Semaphore>,
    decision_tokens: Arc<Mutex<BTreeMap<String, DecisionToken>>>,
    mcp_tokens: Arc<Mutex<BTreeMap<String, DecisionToken>>>,
    active: Arc<AtomicBool>,
    revoked: Arc<AtomicBool>,
    write_gate: Arc<AtomicWriteGate>,
    write_generation: Option<WriteGateGeneration>,
}

impl Client {
    pub async fn open(
        key: Arc<ClientKey>,
        endpoint: Endpoint,
        outbox_dir: PathBuf,
    ) -> Result<Self> {
        let session = match Self::authenticate(&key, &endpoint).await {
            Ok(value) => value,
            Err(error) => {
                if error.is::<Revoked>() {
                    Self::invalidate_cached(&key, &endpoint, &outbox_dir).await?;
                }
                return Err(error);
            }
        };
        let client_id = key.device_id().to_owned();
        let outbox_network = session.proof.network_id.clone();
        let outbox = tokio::task::spawn_blocking(move || {
            Outbox::open(&outbox_dir, &outbox_network, &client_id)
        })
        .await??;
        Self::attach(
            key,
            endpoint,
            session,
            Arc::new(Mutex::new(outbox)),
            Arc::new(Semaphore::new(8)),
            Arc::new(Mutex::new(BTreeMap::new())),
            Arc::new(Mutex::new(BTreeMap::new())),
            Arc::new(ClientGenerations::default()),
            Arc::new(ReplayState::default()),
        )
        .await
    }
    async fn invalidate_cached(
        key: &ClientKey,
        endpoint: &Endpoint,
        outbox_dir: &std::path::Path,
    ) -> Result<()> {
        if !outbox_dir.join("outbox.sqlite3").exists() {
            return Ok(());
        }
        let Some(network) = key.network_id() else {
            return Ok(());
        };
        let network = network.to_owned();
        let id = key.device_id().to_owned();
        let target = endpoint.node_id().to_owned();
        let dir = outbox_dir.to_owned();
        tokio::task::spawn_blocking(move || {
            Outbox::open(&dir, &network, &id)?.invalidate_profile(&target)
        })
        .await?
    }
    pub async fn open_or_offline(
        key: Arc<ClientKey>,
        endpoint: Endpoint,
        outbox_dir: PathBuf,
    ) -> Result<Self> {
        match Self::open(key.clone(), endpoint.clone(), outbox_dir.clone()).await {
            Ok(client) => Ok(client),
            Err(error) if crate::connection::transport_failure(&error) => {
                Self::open_offline(key, endpoint, outbox_dir).await.context(
                    "Node is unreachable and no usable verified offline profile is available",
                )
            }
            Err(error) => Err(error),
        }
    }
    pub async fn open_offline(
        key: Arc<ClientKey>,
        endpoint: Endpoint,
        outbox_dir: PathBuf,
    ) -> Result<Self> {
        let known_network = key.network_id().map(str::to_owned);
        let client_id = key.device_id().to_owned();
        let cache_target = endpoint.node_id().to_owned();
        let (outbox, proof) = tokio::task::spawn_blocking(move || -> Result<_> {
            let network = match known_network {
                Some(network) => network,
                None => Outbox::stored_network(&outbox_dir, &client_id)?,
            };
            let db = Outbox::open(&outbox_dir, &network, &client_id)?;
            let proof = db.cached_profile(&cache_target)?;
            Ok((db, proof))
        })
        .await??;
        Self::offline_generation(
            key,
            endpoint,
            proof,
            Arc::new(Mutex::new(outbox)),
            Arc::new(Semaphore::new(8)),
            Arc::new(Mutex::new(BTreeMap::new())),
            Arc::new(Mutex::new(BTreeMap::new())),
            Arc::new(ClientGenerations::default()),
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn offline_generation(
        key: Arc<ClientKey>,
        endpoint: Endpoint,
        proof: crate::profile::CachedProfile,
        outbox: Arc<Mutex<Outbox>>,
        writes: Arc<Semaphore>,
        decision_tokens: Arc<Mutex<BTreeMap<String, DecisionToken>>>,
        mcp_tokens: Arc<Mutex<BTreeMap<String, DecisionToken>>>,
        generations: Arc<ClientGenerations>,
    ) -> Result<Self> {
        let target = endpoint.node_id().to_owned();
        if let Endpoint::Local(grant) = &endpoint {
            ensure!(
                grant.network_id() == proof.network_id && grant.client_id() == key.device_id(),
                "local grant belongs to another cached profile"
            );
        }
        let authority = proof.verify_offline(&key, &target)?;
        let network = proof.network_id.clone();
        let write_gate = generations.write_gates.for_target(&target)?;
        if proof.write_gate == WriteGate::Forked {
            write_gate.confirm_fork();
        }
        let authority = if write_gate.load() == WriteGate::Forked && !proof.revoked {
            ClientAuthority::PrivateDataOnly {
                reason: OfflineBlockReason::Forked,
            }
        } else {
            authority
        };
        let (events, receiver) = broadcast::channel(128);
        Ok(Self {
            key,
            connection: Connection::disconnected(),
            target,
            network,
            authority,
            offline: true,
            endpoint,
            outbox,
            generations,
            events,
            initial_events: Arc::new(Mutex::new(Some(receiver))),
            replay: Arc::new(ReplayState::default()),
            generation: uuid::Uuid::new_v4().to_string(),
            writes,
            decision_tokens,
            mcp_tokens,
            active: Arc::new(AtomicBool::new(false)),
            revoked: Arc::new(AtomicBool::new(false)),
            write_gate,
            write_generation: None,
        })
    }
    pub async fn reopen_offline(&self, endpoint: Endpoint) -> Result<Self> {
        let target = endpoint.node_id().to_owned();
        let proof = self.stored(move |db| db.cached_profile(&target)).await?;
        let next = Self::offline_generation(
            self.key.clone(),
            endpoint,
            proof,
            self.outbox.clone(),
            self.writes.clone(),
            self.decision_tokens.clone(),
            self.mcp_tokens.clone(),
            self.generations.clone(),
        )?;
        self.close();
        Ok(next)
    }
    pub async fn reconnect_or_offline(&self, endpoint: Endpoint) -> Result<Self> {
        match self.reconnect(endpoint.clone()).await {
            Ok(client) => Ok(client),
            Err(error) if crate::connection::transport_failure(&error) => {
                self.reopen_offline(endpoint).await
            }
            Err(error) => Err(error),
        }
    }
    pub fn is_online(&self) -> bool {
        self.active.load(Ordering::Acquire) && self.connection.is_open()
    }
    pub async fn probe(&self) -> crate::connection::ProbeOutcome {
        if !self.is_online() {
            return crate::connection::ProbeOutcome::Dead;
        }
        self.connection.probe().await
    }
    pub fn target_node(&self) -> &str {
        &self.target
    }
    pub fn offline_block_reason(&self) -> Option<OfflineBlockReason> {
        match self.authority() {
            ClientAuthority::PrivateDataOnly { reason } => Some(reason),
            _ => None,
        }
    }
    pub async fn open_local(
        key: Arc<ClientKey>,
        grant: crate::LocalGrant,
        outbox_dir: PathBuf,
    ) -> Result<Self> {
        Self::open(key, Endpoint::Local(grant), outbox_dir).await
    }
    async fn authenticate(key: &ClientKey, endpoint: &Endpoint) -> Result<AuthenticatedSession> {
        let network = match endpoint {
            Endpoint::Local(grant) => {
                ensure!(
                    grant.client_id() == key.device_id(),
                    "local grant belongs to another client"
                );
                grant.network_id()
            }
            _ => key.network_id().context("client is not enrolled")?,
        }
        .to_owned();
        ensure!(
            key.network_id().is_none_or(|known| known == network),
            "entry belongs to another personal network"
        );
        let connection = Connection::open_endpoint(endpoint, &key.identity).await?;
        let authentication = connection.call("authenticate", json!({})).await?;
        if authentication["revoked"] == true || authentication["node_revoked"] == true {
            return Err(Revoked.into());
        }
        ensure!(
            authentication["network_id"] == network
                && authentication["principal"]["device_id"] == key.device_id(),
            "principal identity mismatch"
        );
        let mut directory = connection.call("directory", json!({})).await?;
        let state: vibeface_secure::membership::NetworkState =
            serde_json::from_value(directory["state"].take())?;
        ensure!(
            state.genesis.network_id == network,
            "Node answered for another network"
        );
        let now = directory["now_ms"]
            .as_u64()
            .context("directory time missing")?;
        let view = state.project_at(now)?;
        let authority = if key.network_id().is_some()
            && authentication["principal"]["source"] == "membership"
        {
            let member = view.client(key.device_id())?;
            ensure!(
                authentication["principal"]["can_manage"] == member.manage,
                "principal permission mismatch"
            );
            ClientAuthority::Membership {
                can_manage: member.manage,
            }
        } else {
            ensure!(
                matches!(endpoint, Endpoint::Local(_))
                    && matches!(
                        authentication["principal"]["source"].as_str(),
                        Some("local_session" | "membership")
                    ),
                "client has no enrolled membership or local grant"
            );
            ClientAuthority::LocalSession
        };
        let node = view.member(endpoint.node_id())?;
        ensure!(
            node.kind == vibeface_secure::membership::IdentityKind::Node,
            "endpoint is not a network Node"
        );
        let proof = crate::profile::CachedProfile {
            network_id: network.clone(),
            client_id: key.device_id().into(),
            target_node: endpoint.node_id().into(),
            state,
            observed_at_ms: now,
            write_gate: WriteGate::Unknown,
            revoked: false,
        };
        Ok(AuthenticatedSession {
            connection,
            authority,
            proof,
        })
    }
    #[allow(clippy::too_many_arguments)]
    async fn attach(
        key: Arc<ClientKey>,
        endpoint: Endpoint,
        session: AuthenticatedSession,
        outbox: Arc<Mutex<Outbox>>,
        writes: Arc<Semaphore>,
        decision_tokens: Arc<Mutex<BTreeMap<String, DecisionToken>>>,
        mcp_tokens: Arc<Mutex<BTreeMap<String, DecisionToken>>>,
        generations: Arc<ClientGenerations>,
        replay_state: Arc<ReplayState>,
    ) -> Result<Self> {
        let AuthenticatedSession {
            connection,
            authority,
            mut proof,
        } = session;
        let network = proof.network_id.clone();
        let (events, receiver) = broadcast::channel(128);
        let state = replay_state.clone();
        let attempt = state.reserve();
        let (events, generation, attempt, replay, answer) =
            subscribe_connection(&connection, &network, state.clone(), events, attempt).await?;
        let write_state = connection.call("write_state", json!({})).await?;
        let gate = WriteGate::from_response(&write_state)?;
        let write_gate = generations.write_gates.for_target(&proof.target_node)?;
        let write_generation = write_gate.begin_generation(gate)?;
        proof.write_gate = gate;
        let cache_gate = write_gate.clone();
        let job = ReadStorageJob::register(generations.read_storage.clone(), outbox.clone());
        tokio::task::spawn_blocking(move || job.cache_profile(&proof, &cache_gate)).await??;
        if !state.commit(&attempt, replay, &answer) {
            connection.close();
            bail!("connection attempt was superseded");
        }
        Ok(Self {
            key,
            connection,
            target: endpoint.node_id().into(),
            network,
            authority,
            offline: false,
            endpoint,
            outbox,
            generations,
            events,
            initial_events: Arc::new(Mutex::new(Some(receiver))),
            replay: state,
            generation,
            writes,
            decision_tokens,
            mcp_tokens,
            active: Arc::new(AtomicBool::new(true)),
            revoked: Arc::new(AtomicBool::new(false)),
            write_gate,
            write_generation: Some(write_generation),
        })
    }
    /// A new Noise generation shares the original durable outbox. Existing requests retain their original target.
    pub async fn reconnect(&self, endpoint: Endpoint) -> Result<Self> {
        let session = match Self::authenticate(&self.key, &endpoint).await {
            Ok(value) => value,
            Err(error) => {
                if error.is::<Revoked>() {
                    let target = endpoint.node_id().to_owned();
                    if target == self.target {
                        self.revoked.store(true, Ordering::Release);
                        self.connection.close();
                    }
                    let job = ReadStorageJob::register(
                        self.generations.read_storage.clone(),
                        self.outbox.clone(),
                    );
                    tokio::task::spawn_blocking(move || job.invalidate_profile(&target)).await??;
                }
                return Err(error);
            }
        };
        ensure!(
            session.proof.network_id == self.network,
            "reconnect cannot switch outbox networks"
        );
        let replay_state = if session.proof.network_id == self.network {
            self.replay.clone()
        } else {
            Arc::new(ReplayState::default())
        };
        let next = Self::attach(
            self.key.clone(),
            endpoint,
            session,
            self.outbox.clone(),
            self.writes.clone(),
            self.decision_tokens.clone(),
            self.mcp_tokens.clone(),
            self.generations.clone(),
            replay_state,
        )
        .await?;
        self.close();
        Ok(next)
    }
    /// Stops queued calls. A request already crossing the transport remains unknown until reconciled.
    pub fn close(&self) {
        self.active.store(false, Ordering::Release);
        self.connection.close();
    }
    fn require_active(&self) -> Result<()> {
        ensure!(
            self.active.load(Ordering::Acquire) && !self.revoked.load(Ordering::Acquire),
            "client generation is closed or revoked"
        );
        Ok(())
    }
    pub fn take_decision_token(&self, operation_id: &str) -> Result<Option<DecisionToken>> {
        Ok(self
            .decision_tokens
            .lock()
            .map_err(|_| anyhow::anyhow!("token lock poisoned"))?
            .remove(operation_id))
    }
    pub fn take_mcp_token(&self, operation_id: &str) -> Result<Option<DecisionToken>> {
        Ok(self
            .mcp_tokens
            .lock()
            .map_err(|_| anyhow::anyhow!("token lock poisoned"))?
            .remove(operation_id))
    }
    pub fn generation(&self) -> &str {
        &self.generation
    }
    pub fn network_id(&self) -> &str {
        &self.network
    }
    pub fn authority(&self) -> ClientAuthority {
        if self.revoked.load(Ordering::Acquire) {
            ClientAuthority::PrivateDataOnly {
                reason: OfflineBlockReason::Revoked,
            }
        } else if self.offline
            && self.write_gate.load() == WriteGate::Forked
            && !matches!(
                self.authority,
                ClientAuthority::PrivateDataOnly {
                    reason: OfflineBlockReason::Revoked
                }
            )
        {
            ClientAuthority::PrivateDataOnly {
                reason: OfflineBlockReason::Forked,
            }
        } else {
            self.authority
        }
    }
    pub fn can_write(&self) -> bool {
        matches!(self.authority(), ClientAuthority::Membership { .. })
            && !self.revoked.load(Ordering::Acquire)
    }
    pub fn can_save_locally(&self) -> bool {
        self.can_write() && self.write_gate.load() != WriteGate::Forked
    }
    pub fn can_control(&self) -> bool {
        self.is_online() && self.can_write()
    }
    pub fn can_send_online(&self) -> bool {
        self.active.load(Ordering::Acquire)
            && self.connection.is_open()
            && self
                .write_generation
                .is_some_and(|generation| self.write_gate.is_writable(generation))
            && self.can_write()
    }
    pub fn can_configure_node(&self) -> bool {
        !self.revoked.load(Ordering::Acquire)
            && matches!(
                self.authority(),
                ClientAuthority::LocalSession | ClientAuthority::Membership { can_manage: true }
            )
    }
    pub fn management_session(&self) -> Result<crate::Session<'_>> {
        self.require_active()?;
        ensure!(
            self.can_write(),
            "local session does not grant personal-network membership"
        );
        Ok(self
            .key
            .session(self.connection.clone(), self.endpoint.clone()))
    }
    pub fn client_id(&self) -> &str {
        self.key.device_id()
    }
    pub fn subscribe(&self) -> broadcast::Receiver<ClientEvent> {
        let receiver = self
            .initial_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .unwrap_or_else(|| self.events.subscribe());
        if self.replay.take_resync() {
            let _ = self.events.send(ClientEvent {
                generation: self.generation.clone(),
                network_id: self.network.clone(),
                payload: json!({"type":"resync_required"}),
            });
        }
        receiver
    }
    async fn stored<T: Send + 'static>(
        &self,
        task: impl FnOnce(&mut Outbox) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let outbox = self.outbox.clone();
        tokio::task::spawn_blocking(move || {
            let mut store = outbox
                .lock()
                .map_err(|_| anyhow::anyhow!("outbox lock poisoned"))?;
            task(&mut store)
        })
        .await?
    }
    pub async fn next_input_sequence(
        &self,
        conversation_id: &str,
        target: &InputTarget,
    ) -> Result<u64> {
        ensure!(
            self.can_save_locally(),
            "this profile cannot stage network inputs"
        );
        let lane = input_lane(conversation_id, target)?;
        self.stored(move |db| db.reserve_sequence(&lane)).await
    }
    pub async fn pending(&self) -> Result<Vec<OperationSnapshot>> {
        self.stored(|db| {
            Ok(db
                .snapshots()?
                .into_iter()
                .filter(|snapshot| snapshot.state != OperationState::Accepted)
                .collect())
        })
        .await
    }
    pub async fn pending_inputs(&self) -> Result<Vec<PendingInput>> {
        self.stored(|db| {
            let mut pending = Vec::new();
            for operation in db.operations()? {
                if let Some(item) = input::pending_from_operation(&operation)? {
                    pending.push(item);
                }
            }
            Ok(pending)
        })
        .await
    }
    /// Returns durable, unresolved task revisions for a task, including operations
    /// recovered after reopening the outbox.
    pub async fn pending_task_revisions(&self, task_id: &str) -> Result<Vec<OperationSnapshot>> {
        let task_id = task_id.to_owned();
        self.stored(move |db| {
            let mut pending = Vec::new();
            for operation in db.operations()? {
                if operation.snapshot.state == OperationState::Accepted {
                    continue;
                }
                let request: Value = serde_json::from_slice(&operation.bytes)?;
                if request["params"]["method"] != "workspace_command" {
                    continue;
                }
                let command: WorkspaceCommand = serde_json::from_value(
                    request["params"]["command"].clone(),
                )?;
                if matches!(command, WorkspaceCommand::ReviseTask { task_id: id, .. } if id == task_id) {
                    pending.push(operation.snapshot);
                }
            }
            Ok(pending)
        })
        .await
    }
    /// Returns unresolved durable memory operations for a conversation.
    pub async fn pending_memory_operations(
        &self,
        conversation_id: &str,
    ) -> Result<Vec<OperationSnapshot>> {
        let conversation_id = conversation_id.to_owned();
        self.stored(move |db| {
            let mut pending = Vec::new();
            for operation in db.operations()? {
                if operation.snapshot.state == OperationState::Accepted {
                    continue;
                }
                if let Reconciliation::Memory {
                    conversation_id: scope,
                    ..
                } = &operation.reconciliation
                    && scope == &conversation_id
                {
                    pending.push(operation.snapshot);
                }
            }
            Ok(pending)
        })
        .await
    }
    pub async fn read_notification_record(
        &self,
        notification_id: String,
        conversation_id: String,
        target: InputTarget,
    ) -> Result<Value> {
        self.require_active()?;
        let response = self
            .read(ReadRequest::NotificationRecord {
                notification_id: notification_id.clone(),
                conversation_id: conversation_id.clone(),
                target: target.clone(),
            })
            .await?;
        self.require_active()?;
        parse_notification_record(response, &notification_id, &conversation_id, &target)
    }
    pub async fn query_input(&self, operation_id: &str) -> Result<Value> {
        self.require_active()?;
        let id = operation_id.to_owned();
        let connected = self.target.clone();
        let operation = self.stored(move |db| db.get(&id)).await?;
        ensure!(
            operation.snapshot.target_node == self.target
                && operation.snapshot.network_id == self.network_id()
                && operation.snapshot.client_id == self.client_id(),
            "operation belongs to another endpoint or identity"
        );
        let params = input::input_reconcile_params(&operation, &connected)?;
        let value = self.connection.call("rpc", params).await?;
        let network = self.network_id().to_owned();
        let client = self.client_id().to_owned();
        let id = operation_id.to_owned();
        self.stored(move |db| {
            let mut operation = db.get(&id)?;
            input::apply_input_query(db, &mut operation, &value, &network, &client, &connected)
        })
        .await
    }
    // TS `confirmInputEntry` only throws (packages/client/src/workspace/context.tsx:1233-1236); Rust outbox always records entry_device_id.
    pub async fn retry_input(&self, operation_id: &str) -> Result<()> {
        self.require_active()?;
        ensure!(self.can_save_locally(), "profile is not writable");
        let id = operation_id.to_owned();
        let connected = self.target.clone();
        let operation = self.stored(move |db| db.get(&id)).await?;
        ensure!(
            matches!(operation.reconciliation, Reconciliation::Input { .. }),
            "operation is not a pending input"
        );
        let pending = input::pending_from_operation(&operation)?
            .context("input operation missing pending view")?;
        ensure!(
            pending.rejection_code != Some(InputRejectionCode::InputMissing),
            "这条输入的送达结果仍未确认"
        );
        ensure!(
            pending.rejection_code != Some(InputRejectionCode::InputConflict),
            "设备保存的原输入和本地内容不同，已保留两边内容。请先查看原输入。"
        );
        if pending.delivery == InputDelivery::Saved
            && pending.rejection_code == Some(InputRejectionCode::InputNotSaved)
            && pending.receipt.is_none()
        {
            ensure!(
                pending.rejection_code != Some(InputRejectionCode::InputNotSaved)
                    || !pending.entry_device_id.is_empty(),
                "这条输入缺少原设备记录，已保留原内容。"
            );
            input::ensure_input_entry(&connected, &pending.entry_device_id)?;
            let id = operation_id.to_owned();
            self.stored(move |db| db.retry_saved_input(&id).map(|_| ()))
                .await?;
            self.send_staged(operation_id).await?;
            return Ok(());
        }
        self.query_input(operation_id).await?;
        let operation = self
            .stored({
                let id = operation_id.to_owned();
                move |db| db.get(&id)
            })
            .await?;
        let pending = input::pending_from_operation(&operation)?
            .context("input operation missing pending view")?;
        let receipt = pending.receipt.context("重试前需要先查询输入回执")?;
        if pending.delivery != InputDelivery::Accepted
            || pending.release_expected_event.is_some()
            || receipt.stage != InputReceiptStage::Refused
            || !receipt.retry_safe
            || receipt
                .control_event
                .as_ref()
                .is_none_or(|value| value.trim().is_empty())
        {
            return Ok(());
        }
        ensure!(
            pending.rejection_code != Some(InputRejectionCode::InputConflict),
            "设备保存的原输入和本地内容不同，已保留两边内容。请先查看原输入。"
        );
        let control_event = receipt.control_event.clone().unwrap();
        let message_id = pending.message_id.clone();
        let release = self
            .stage(Action::Workspace {
                command: WorkspaceCommand::ControlInput {
                    message_id: message_id.clone(),
                    expected_event: control_event.clone(),
                    action: InputControl::Release,
                },
            })
            .await?;
        let command_id = release.id.clone();
        let id = operation_id.to_owned();
        let expected_event = control_event.clone();
        let receipt_value = serde_json::to_value(&receipt)?;
        self.stored(move |db| {
            let mut op = db.get(&id)?;
            let extras = op.input.get_or_insert_with(InputExtras::default);
            extras.release_expected_event = Some(expected_event);
            extras.release_command_id = Some(command_id);
            if extras.receipt.is_none() {
                extras.receipt = Some(receipt_value);
            }
            op.snapshot.state = OperationState::Unknown;
            db.persist(&op)
        })
        .await?;
        self.send_staged(&release.id).await?;
        self.query_input(operation_id).await?;
        Ok(())
    }
    pub async fn release_input(&self, operation_id: &str) -> Result<()> {
        self.require_active()?;
        let id = operation_id.to_owned();
        let operation = self.stored(move |db| db.get(&id)).await?;
        let pending = input::pending_from_operation(&operation)?
            .context("operation is not a pending input")?;
        ensure!(
            pending.rejection_code != Some(InputRejectionCode::InputMissing),
            "这条输入的送达结果仍未确认"
        );
        ensure!(
            pending.rejection_code != Some(InputRejectionCode::InputConflict),
            "设备保存的原输入和本地内容不同，已保留两边内容。请先查看原输入。"
        );
        if pending.delivery == InputDelivery::Unknown
            || pending.delivery == InputDelivery::Submitting
            || pending.delivery == InputDelivery::Accepted
            || pending.receipt.is_some()
            || pending.release_expected_event.is_some()
            || pending.release_command_id.is_some()
        {
            self.query_input(operation_id).await?;
            let operation = self
                .stored({
                    let id = operation_id.to_owned();
                    move |db| db.get(&id)
                })
                .await?;
            let checked = input::pending_from_operation(&operation)?
                .context("input operation missing pending view")?;
            ensure!(
                checked.message_id == pending.message_id
                    && checked.conversation_id == pending.conversation_id
                    && checked.target == pending.target,
                "本地输入已变化，内容仍保留。请再查询。"
            );
            ensure!(
                checked.rejection_code != Some(InputRejectionCode::InputConflict)
                    && checked.delivery == InputDelivery::Accepted
                    && checked
                        .receipt
                        .as_ref()
                        .is_some_and(|receipt| { receipt.stage == InputReceiptStage::Refused })
                    && checked.release_expected_event.is_none()
                    && checked.release_command_id.is_none(),
                "这条输入还不能关闭提醒，原内容已保留。请继续查询结果。"
            );
        } else {
            ensure!(
                pending.delivery == InputDelivery::Saved && pending.receipt.is_none(),
                "这条输入还不能关闭提醒，原内容已保留。请继续查询结果。"
            );
        }
        let id = operation_id.to_owned();
        if self
            .stored({
                let id = id.clone();
                move |db| db.delete_unsubmitted_input(&id)
            })
            .await?
        {
            return Ok(());
        }
        // A concurrent claim crossed the local deletion boundary. Re-read and use the query-first path.
        self.query_input(operation_id).await?;
        let id = operation_id.to_owned();
        self.stored(move |db| {
            let op = db.get(&id)?;
            ensure!(
                op.snapshot.state != OperationState::Sending,
                "输入正在发送，原记录已保留。请继续查询结果。"
            );
            ensure!(
                op.snapshot.state == OperationState::Accepted,
                "这条输入还不能关闭提醒，原内容已保留。请继续查询结果。"
            );
            ensure!(
                op.input
                    .as_ref()
                    .and_then(|extras| extras.receipt.as_ref())
                    .is_some(),
                "这条输入还不能关闭提醒，原内容已保留。请继续查询结果。"
            );
            db.delete_operation(&id)
        })
        .await?;
        Ok(())
    }
    pub async fn review_settings(&self, id: &str) -> Result<crate::SettingsReview> {
        let id = id.to_owned();
        let target = self.target.clone();
        self.stored(move |db| {
            let review = db.review_settings(&id)?;
            ensure!(
                review.target_node == target,
                "return to the original Node before reviewing this operation"
            );
            Ok(review)
        })
        .await
    }
    pub async fn close_unknown_settings(
        &self,
        review: crate::SettingsReview,
        note: String,
    ) -> Result<Vec<OperationSnapshot>> {
        ensure!(
            review.network_id == self.network_id()
                && review.client_id == self.client_id()
                && review.target_node == self.target,
            "review belongs to another profile or Node"
        );
        self.stored(move |db| db.close_unknown_settings(&review, &note))
            .await
    }
    pub async fn dismiss_rejected(&self, id: &str) -> Result<()> {
        self.require_active()?;
        let id = id.to_owned();
        self.stored(move |db| db.dismiss_rejected(&id)).await
    }
    pub async fn store_attachment(&self, name: String, data: Vec<u8>) -> Result<Attachment> {
        ensure!(
            self.can_save_locally(),
            "this profile cannot retain new input attachments"
        );
        let revoked = self.revoked.clone();
        self.stored(move |db| {
            ensure!(!revoked.load(Ordering::Acquire), "profile was revoked");
            db.store_attachment(&name, &data)
        })
        .await
    }
    pub async fn retain_attachments(&self, owner: &str, references: Vec<Attachment>) -> Result<()> {
        ensure!(
            self.can_save_locally(),
            "this profile cannot retain input drafts"
        );
        let owner = owner.to_owned();
        let revoked = self.revoked.clone();
        self.stored(move |db| {
            ensure!(!revoked.load(Ordering::Acquire), "profile was revoked");
            db.retain_attachments(&owner, &references)
        })
        .await
    }
    pub async fn release_attachments(&self, owner: &str) -> Result<()> {
        self.require_active()?;
        let active = self.active.clone();
        let owner = owner.to_owned();
        self.stored(move |db| {
            ensure!(
                active.load(Ordering::Acquire),
                "draft belongs to a closed client"
            );
            db.release_attachments(&owner)
        })
        .await
    }
    pub async fn attachment_owners(&self) -> Result<Vec<String>> {
        self.stored(|db| db.attachment_owners()).await
    }
    /// The owning UI supplies all current selections. Pending writes protect their own content independently.
    pub async fn collect_attachments(&self, keep: Vec<Attachment>) -> Result<()> {
        self.require_active()?;
        let active = self.active.clone();
        self.stored(move |db| {
            ensure!(
                active.load(Ordering::Acquire),
                "selection belongs to a closed client"
            );
            db.collect_attachments(&keep)
        })
        .await
    }
    /// After aborting and joining reads/reconnects, wait for their cache jobs to release
    /// this outbox. Generations sharing the outbox share this tracker. This does not wait
    /// for network requests or mutation jobs.
    pub async fn wait_for_read_storage(&self) {
        let mut pending = self.generations.read_storage.subscribe();
        loop {
            let count = *pending.borrow_and_update();
            if count == 0 {
                return;
            }
            pending
                .changed()
                .await
                .expect("waiting Client retains the read storage tracker");
        }
    }

    pub async fn read(&self, request: ReadRequest) -> Result<Value> {
        self.require_active()?;
        let update_gate = matches!(&request, ReadRequest::WriteState);
        if update_gate {
            self.write_gate.observe(
                self.write_generation
                    .context("offline profile has no write generation")?,
                WriteGate::Unknown,
            );
        }
        let value = read_connection(&self.connection, request).await;
        if update_gate {
            let observed = match &value {
                Ok(value) => WriteGate::from_response(value),
                Err(_) => Ok(WriteGate::Unknown),
            };
            if let Ok(gate) = &observed
                && value.is_ok()
            {
                // The owner check and observation share one CAS, including before
                // reconnect closes this generation's still-active connection.
                self.write_gate.observe(
                    self.write_generation
                        .context("offline profile has no write generation")?,
                    *gate,
                );
            }
            let target = self.target.clone();
            let gate = self.write_gate.clone();
            let job = ReadStorageJob::register(
                self.generations.read_storage.clone(),
                self.outbox.clone(),
            );
            tokio::task::spawn_blocking(move || job.cache_write_gate(&target, &gate)).await??;
            observed?;
        }
        value
    }

    /// Read the personal workspace snapshot through its public protocol DTO.
    pub async fn read_workspace_state(
        &self,
    ) -> Result<vibeface_protocol::workspace::WorkspaceState> {
        decode_workspace_state(self.read(ReadRequest::Workspace).await?)
    }
    pub async fn stage(&self, action: Action) -> Result<OperationSnapshot> {
        self.stage_after(action, vec![]).await
    }
    pub async fn stage_after(
        &self,
        action: Action,
        mut prerequisites: Vec<String>,
    ) -> Result<OperationSnapshot> {
        let policy = action.policy();
        ensure!(
            match policy {
                ActionPolicy::SafetyStop => self.can_write(),
                ActionPolicy::MemberWrite
                | ActionPolicy::ManagingMemberWrite
                | ActionPolicy::NodeControl
                | ActionPolicy::EnableLocalAccess => self.can_save_locally(),
            },
            "this profile cannot stage this intent"
        );
        let requires_manager = match policy {
            ActionPolicy::MemberWrite | ActionPolicy::SafetyStop => false,
            ActionPolicy::ManagingMemberWrite
            | ActionPolicy::NodeControl
            | ActionPolicy::EnableLocalAccess => true,
        };
        if requires_manager {
            ensure!(
                matches!(
                    self.authority,
                    ClientAuthority::Membership { can_manage: true }
                ),
                "operation requires a managing member"
            );
        }
        prerequisites.sort();
        prerequisites.dedup();
        let client = self.clone();
        self.stored(move |db| client.stage_in(db, action, prerequisites))
            .await
    }
    fn stage_in(
        &self,
        db: &mut Outbox,
        mut action: Action,
        prerequisites: Vec<String>,
    ) -> Result<OperationSnapshot> {
        let permits_fork = match action.policy() {
            ActionPolicy::MemberWrite | ActionPolicy::ManagingMemberWrite => false,
            ActionPolicy::NodeControl
            | ActionPolicy::EnableLocalAccess
            | ActionPolicy::SafetyStop => true,
        };
        ensure!(
            !self.revoked.load(Ordering::Acquire)
                && (!self.offline || self.can_write())
                && (self.write_gate.load() != WriteGate::Forked || permits_fork),
            "known revoked or forked profile cannot stage new network work"
        );
        let known=match &action {
            Action::Input {input,..}=>Some(input.message_id.clone()),
            Action::Workspace {command}=>Some(self.operation_id("workspace",&json!({"type":"workspace_commanded","command":command}))?),
            Action::Memory {conversation_id,memory_id,base,after}=>Some(self.operation_id(conversation_id,&json!({"type":"memory_controlled","memory_id":memory_id,"base":base,"after":after}))?),
            Action::SetOwner {conversation_id,scheduler_node,epoch}=>Some(self.operation_id(conversation_id,&json!({"type":"conversation_owner","scheduler_node":scheduler_node,"epoch":epoch}))?),
            Action::DismissWork {conversation_id,work_id}=>Some(self.operation_id(conversation_id,&json!({"type":"notification_acked","notification_id":work_id,"client_id":"inbox"}))?),
            Action::DismissQuestion {conversation_id,question_id}=>Some(self.operation_id(conversation_id,&json!({"type":"notification_acked","notification_id":question_id,"client_id":"inbox-question"}))?),
            _=>None,
        };
        if let Some(id) = known
            && let Some(original) = db.find(&id)?
        {
            ensure!(
                original.snapshot.target_node == self.target
                    && original.prerequisites == prerequisites,
                "original operation target or prerequisite cannot change"
            );
            if let Action::Input {
                conversation_id,
                input,
            } = &action
            {
                let request: Value = serde_json::from_slice(&original.bytes)?;
                let mut stored = request["params"].clone();
                stored
                    .as_object_mut()
                    .context("stored input params missing")?
                    .remove("method");
                stored
                    .as_object_mut()
                    .context("stored input params missing")?
                    .remove("attestation");
                let mut wanted = serde_json::to_value(input)?;
                wanted["conversation_id"] = json!(conversation_id);
                if input.route.sequence == 0 {
                    wanted["sequence"] = stored["sequence"].clone();
                }
                ensure!(
                    wanted == stored,
                    "original input contents or CAS cannot change"
                );
            }
            return Ok(original.snapshot);
        }
        if let Action::Input {
            conversation_id,
            input,
        } = &mut action
            && input.route.sequence == 0
        {
            input.route.sequence =
                db.reserve_sequence(&input_lane(conversation_id, &input.route.target)?)?;
        }
        let mut operation = self.prepare(action)?;
        operation.prerequisites = prerequisites;
        db.prepare(&operation)
    }
    /// Local staging survives transport loss; only an admitted writer changes Prepared to Unknown.
    pub async fn submit(&self, action: Action) -> Result<OperationSnapshot> {
        let policy = action.policy();
        if matches!(self.authority, ClientAuthority::LocalSession) {
            ensure!(
                policy != ActionPolicy::EnableLocalAccess,
                "only a managing member can enable local access"
            );
        }
        let allowed = match policy {
            ActionPolicy::NodeControl | ActionPolicy::EnableLocalAccess => {
                self.can_configure_node() && self.active.load(Ordering::Acquire)
            }
            ActionPolicy::ManagingMemberWrite => {
                self.can_save_locally()
                    && matches!(
                        self.authority,
                        ClientAuthority::Membership { can_manage: true }
                    )
            }
            ActionPolicy::SafetyStop => self.can_write(),
            ActionPolicy::MemberWrite => self.can_save_locally(),
        };
        ensure!(allowed, "this client is not authorized for this operation");
        let client = self.clone();
        let staged = self
            .stored(move |db| client.stage_in(db, action, vec![]))
            .await?;
        if staged.state != OperationState::Prepared {
            return Ok(staged);
        }
        self.send_staged(&staged.id).await
    }
    pub async fn send_staged(&self, id: &str) -> Result<OperationSnapshot> {
        let permit = self.writes.clone().acquire_owned().await?;
        let client = self.clone();
        let id = id.to_owned();
        tokio::spawn(async move {
            let _permit = permit;
            client.send_prepared(id).await
        })
        .await?
    }
    async fn send_prepared(&self, id: String) -> Result<OperationSnapshot> {
        let lookup = id.clone();
        let operation = self.stored(move |db| db.get(&lookup)).await?;
        ensure!(
            operation.snapshot.target_node == self.target,
            "original operation cannot switch target"
        );
        if operation.snapshot.state != OperationState::Prepared
            || !self.active.load(Ordering::Acquire)
            || !self.connection.is_open()
        {
            return Ok(operation.snapshot);
        }
        let policy = policy::stored_policy(&operation)?;
        let network_write = match policy {
            ActionPolicy::MemberWrite | ActionPolicy::ManagingMemberWrite => {
                if !self.can_send_online() {
                    return Ok(operation.snapshot);
                }
                if policy == ActionPolicy::ManagingMemberWrite {
                    ensure!(
                        matches!(
                            self.authority,
                            ClientAuthority::Membership { can_manage: true }
                        ),
                        "delivery requires current management permission"
                    );
                }
                true
            }
            ActionPolicy::SafetyStop => {
                if !self.can_control() {
                    return Ok(operation.snapshot);
                }
                false
            }
            ActionPolicy::NodeControl | ActionPolicy::EnableLocalAccess => {
                ensure!(
                    self.can_configure_node(),
                    "Node operation requires current owner permission"
                );
                false
            }
        };
        let claimed = {
            let mut db = self
                .outbox
                .lock()
                .map_err(|_| anyhow::anyhow!("outbox lock poisoned"))?;
            if !db.can_begin(&id)? {
                None
            } else {
                Some(db.claim(&id)?)
            }
        };
        let Some(_) = claimed else {
            return self.stored(move |db| Ok(db.get(&id)?.snapshot)).await;
        };
        let mut claim_guard = ClaimGuard {
            outbox: self.outbox.clone(),
            id: id.clone(),
            armed: true,
        };
        let bind_id = id.clone();
        let bind_target = self.target.clone();
        let mut operation = self
            .stored(move |db| {
                let mut op = db.get(&bind_id)?;
                input::record_message_submit_start(&mut op, &bind_target);
                db.persist(&op)?;
                Ok(op)
            })
            .await?;
        operation = self.bind_delivery_effect(operation).await?;
        let begin_id = id.clone();
        self.stored(move |db| db.begin(&begin_id)).await?;
        claim_guard.disarm();
        let sent = async {
            if let Some(conversation_id) = &operation.upload_scope {
                for attachment in &operation.attachments {
                    self.upload(conversation_id, attachment).await?;
                }
            }
            self.require_active()?;
            let before = self.clone();
            let begin_id = id.clone();
            let callback: crate::connection::BeforeWrite = Box::new(move || {
                Box::pin(async move {
                    before.require_active()?;
                    let active = before.active.clone();
                    let gate = before.write_gate.clone();
                    let write_generation = before.write_generation;
                    let revoked = before.revoked.clone();
                    before
                        .stored(move |db| {
                            let writable = write_generation
                                .is_some_and(|generation| gate.is_writable(generation));
                            ensure!(
                                active.load(Ordering::Acquire)
                                    && !revoked.load(Ordering::Acquire)
                                    && (!network_write || writable),
                                "operation was not admitted under current authority"
                            );
                            let op = db.get(&begin_id)?;
                            ensure!(
                                op.snapshot.state == OperationState::Unknown,
                                "operation was not admitted for sending"
                            );
                            Ok(())
                        })
                        .await
                })
            });
            self.connection
                .call_staged(operation.bytes.clone(), callback)
                .await
        }
        .await;
        match sent {
            Ok(mut result) => {
                let request: Value = serde_json::from_slice(&operation.bytes)?;
                if matches!(
                    request["method"].as_str(),
                    Some("create_decision_token" | "create_mcp_token")
                ) {
                    let token = result
                        .as_object_mut()
                        .and_then(|o| o.remove("token"))
                        .context("created token missing")?;
                    let token = zeroize::Zeroizing::new(
                        token.as_str().context("invalid token")?.to_owned(),
                    );
                    let token_id = result["token_id"]
                        .as_str()
                        .context("token ID missing")?
                        .to_owned();
                    let target = if request["method"] == "create_mcp_token" {
                        &self.mcp_tokens
                    } else {
                        &self.decision_tokens
                    };
                    let mut secrets = target
                        .lock()
                        .map_err(|_| anyhow::anyhow!("token lock poisoned"))?;
                    ensure!(
                        secrets.len() < 16,
                        "copy or discard previously created tokens first"
                    );
                    secrets.insert(id.clone(), DecisionToken { token_id, token });
                }
                let snapshot_bytes = operation.bytes.clone();
                if let Some(state) = validate_result(&operation, &result)? {
                    self.stored({
                        let id = id.clone();
                        let result = result.clone();
                        move |db| {
                            let mut op = db.get(&id)?;
                            input::record_message_outcome(&mut op, &result)?;
                            db.persist(&op)?;
                            db.settle(&id, state, result)
                        }
                    })
                    .await
                } else {
                    self.stored({
                        let id = id.clone();
                        let result = result.clone();
                        move |db| {
                            let mut op = db.get(&id)?;
                            input::record_message_outcome(&mut op, &result)?;
                            ensure!(op.bytes == snapshot_bytes, "input bytes changed after send");
                            db.persist(&op)?;
                            db.observe_unknown(&id, result)
                        }
                    })
                    .await
                }
            }
            // Generic RPC errors do not prove no side effect; only method-specific receipts settle a write.
            Err(_) => {
                self.stored(move |db| {
                    let mut op = db.get(&id)?;
                    input::record_message_transport_failure(&mut op);
                    if op.snapshot.state == OperationState::Sending {
                        op.snapshot.state = OperationState::Unknown;
                    }
                    db.persist(&op)?;
                    Ok(op.snapshot)
                })
                .await
            }
        }
    }
    pub async fn reconcile(&self, id: &str) -> Result<OperationSnapshot> {
        self.require_active()?;
        let id = id.to_owned();
        let op = self.stored(move |db| db.get(&id)).await?;
        ensure!(
            op.snapshot.target_node == self.target
                && op.snapshot.network_id == self.network_id()
                && op.snapshot.client_id == self.client_id(),
            "operation belongs to another endpoint or identity"
        );
        if op.snapshot.state == OperationState::Prepared {
            return self.send_staged(&op.snapshot.id).await;
        }
        if op.snapshot.state != OperationState::Unknown {
            return Ok(op.snapshot);
        }
        if matches!(&op.reconciliation, Reconciliation::DeliveryBatch { .. }) {
            return self.reconcile_delivery_batch(op).await;
        }
        if matches!(&op.reconciliation, Reconciliation::DeliveryFlush { .. }) {
            // No authoritative flush receipt exists. A budget balance is not an admission receipt.
            return Ok(op.snapshot);
        }
        let result=match &op.reconciliation {
            Reconciliation::Input {conversation_id,message_id,target} => self.connection.call("rpc",json!({"method":"input_receipt","conversation_id":conversation_id,"message_id":message_id,"target":target})).await?,
            Reconciliation::Memory {conversation_id,memory_id} => self.connection.call("rpc",json!({"method":"memory_state","conversation_id":conversation_id,"memory_id":memory_id,"operation_id":op.snapshot.id})).await?,
            Reconciliation::Signed {scope_id,body,attestation} => self.connection.call("rpc",json!({"method":"signed_receipt","scope_id":scope_id,"body":body,"attestation":attestation})).await?,
            Reconciliation::Workspace => {
                let mut request:Value=serde_json::from_slice(&op.bytes)?;
                let mut params=request["params"].take();params["method"]=json!("workspace_command_receipt");
                self.connection.call("rpc",params).await?
            }
            Reconciliation::Delivery { intent_id, order_id, operation } => {
                let order_id = if let Some(id) = order_id {
                    Some(id.clone())
                } else if let Some(intent) = intent_id {
                    let found = self.connection
                        .call("delivery", json!({"op":"find_intent","intent_id":intent}))
                        .await?;
                    let order = &found["order"];
                    if order.is_null() {
                        None
                    } else {
                        if operation == "prepare" {
                            ensure!(
                                order["intent_id"] == *intent,
                                "delivery intent lookup mismatch"
                            );
                            ensure!(
                                valid_hash(&order["order_id"]),
                                "delivery intent lookup order ID is missing or invalid"
                            );
                        }
                        Some(
                            order["order_id"]
                                .as_str()
                                .context("delivery order ID missing")?
                                .to_owned(),
                        )
                    }
                } else {
                    None
                };
                if let Some(id) = order_id {
                    let result = self.connection
                        .call("delivery", json!({"op":"receipt","order_id":id}))
                        .await?;
                    if operation == "prepare" && !result["receipt"].is_null() {
                        ensure!(
                            result["receipt"]["order_id"] == id,
                            "delivery prepare receipt order ID mismatch"
                        );
                        ensure!(
                            result["order"]["order_id"] == id,
                            "delivery prepare readback order ID mismatch"
                        );
                    }
                    result
                } else {
                    Value::Null
                }
            }
            Reconciliation::Settings {kind}=>self.connection.call(crate::settings::read_method(*kind),json!({})).await?,
            Reconciliation::Unanswered {conversation_id,..}=>self.connection.call("rpc",json!({"method":"conversation","conversation_id":conversation_id})).await?,
            Reconciliation::StopReply {conversation_id,..}=>self.connection.call("rpc",json!({"method":"conversation","conversation_id":conversation_id})).await?,
            Reconciliation::StopWork {conversation_id,work_id}=>self.connection.call("rpc",json!({"method":"work_detail","conversation_id":conversation_id,"work_id":work_id})).await?,
            Reconciliation::DeliveryBatch { .. } | Reconciliation::DeliveryFlush { .. } | Reconciliation::Manual => return Ok(op.snapshot),
        };
        let state = match &op.reconciliation {
            Reconciliation::Input {
                message_id, target, ..
            } => {
                ensure!(
                    result["message_id"] == *message_id
                        && result["target"] == serde_json::to_value(target)?,
                    "receipt identifies another input"
                );
                match result["stage"].as_str() {
                    Some(
                        "entry_accepted" | "owner_accepted" | "submitting" | "provider_accepted"
                        | "associated" | "refused",
                    ) => {
                        let mut original: Value = serde_json::from_slice(&op.bytes)?;
                        let mut body = original["params"].take();
                        let object = body.as_object_mut().context("stored input body missing")?;
                        let scope = object
                            .remove("conversation_id")
                            .context("input conversation missing")?;
                        let attestation = object
                            .remove("attestation")
                            .context("input signature missing")?;
                        object.remove("method");
                        object.insert("type".into(), json!("input_posted"));
                        let proof=self.connection.call("rpc",json!({"method":"signed_receipt","scope_id":scope,"body":body,"attestation":attestation})).await?;
                        ensure!(
                            proof["network_id"] == op.snapshot.network_id
                                && proof["client_id"] == op.snapshot.client_id
                                && proof["scope_id"] == scope,
                            "input signed receipt identity mismatch"
                        );
                        match proof["receipt"].as_str() {
                            Some("recorded") => {
                                ensure!(
                                    valid_hash(&proof["event_hash"]),
                                    "input has no signed event evidence"
                                );
                                Some(OperationState::Accepted)
                            }
                            Some("not_seen_here") => None,
                            _ => anyhow::bail!("invalid signed input receipt"),
                        }
                    }
                    Some("unknown") => None,
                    _ => anyhow::bail!("invalid input receipt stage"),
                }
            }
            Reconciliation::Memory { memory_id, .. } => {
                if !result["current"].is_null() {
                    validate_memory_state(&result["current"], memory_id)?;
                }
                match result["receipt"].as_str() {
                    Some("recorded") => {
                        ensure!(
                            result["current"]["memory_id"] == *memory_id
                                && result["current"]["metadata"]["revision"] == op.snapshot.id,
                            "memory receipt identity mismatch"
                        );
                        Some(OperationState::Accepted)
                    }
                    Some("superseded") => {
                        ensure!(
                            result["current"]["metadata"]["revision"] != op.snapshot.id,
                            "superseded memory receipt mismatch"
                        );
                        Some(OperationState::Rejected)
                    }
                    Some("not_seen_here") => None,
                    _ => anyhow::bail!("invalid memory receipt"),
                }
            }
            Reconciliation::Signed { scope_id, .. } => {
                ensure!(
                    result["network_id"] == op.snapshot.network_id
                        && result["client_id"] == op.snapshot.client_id
                        && result["scope_id"] == *scope_id,
                    "signed receipt identity mismatch"
                );
                match result["receipt"].as_str() {
                    Some("recorded") => {
                        ensure!(
                            valid_hash(&result["event_hash"]),
                            "missing signed event evidence"
                        );
                        Some(OperationState::Accepted)
                    }
                    Some("not_seen_here") => None,
                    _ => anyhow::bail!("invalid signed receipt"),
                }
            }
            Reconciliation::Workspace => {
                ensure!(
                    result["network_id"] == op.snapshot.network_id
                        && result["client_id"] == op.snapshot.client_id
                        && result["command_id"] == op.snapshot.id,
                    "workspace receipt identity mismatch"
                );
                match result["receipt"].as_str() {
                    Some("recorded") => {
                        ensure!(
                            valid_hash(&result["event_hash"]),
                            "workspace receipt has no event evidence"
                        );
                        Some(OperationState::Accepted)
                    }
                    Some("not_seen_here") => None,
                    _ => anyhow::bail!("invalid workspace receipt"),
                }
            }
            Reconciliation::Delivery {
                intent_id,
                order_id,
                operation,
            } => {
                if result.is_null() {
                    None
                } else {
                    let receipt = &result["receipt"];
                    if receipt.is_null() {
                        return Ok(op.snapshot);
                    }
                    ensure!(
                        receipt["network_id"] == op.snapshot.network_id
                            && receipt["node_id"] == op.snapshot.target_node,
                        "delivery receipt identity mismatch"
                    );
                    if let Some(id) = intent_id {
                        ensure!(receipt["intent_id"] == *id, "delivery intent mismatch");
                    }
                    if let Some(id) = order_id {
                        ensure!(receipt["order_id"] == *id, "delivery order mismatch");
                    }
                    let request: Value = serde_json::from_slice(&op.bytes)?;
                    if operation == "prepare" {
                        validate_delivery_prepare(&request["params"], &result["order"])?;
                        ensure!(
                            result["order"]["role"] == "sender"
                                && result["order"]["source_peer"] == op.snapshot.target_node,
                            "prepared receipt belongs to another sender Node"
                        );
                    }
                    match operation.as_str() {
                        "prepare" => Some(OperationState::Accepted),
                        "confirm"
                            if receipt["confirmed"] == true
                                && receipt["authorized_by"] == op.snapshot.client_id =>
                        {
                            Some(OperationState::Accepted)
                        }
                        "accept"
                            if receipt["accepted"] == true
                                && receipt["authorized_by"] == op.snapshot.client_id =>
                        {
                            Some(OperationState::Accepted)
                        }
                        _ => None,
                    }
                }
            }
            Reconciliation::Settings { kind } => {
                let request: Value = serde_json::from_slice(&op.bytes)?;
                crate::settings::goal_matches(*kind, &request["params"], &result)
                    .then_some(OperationState::Accepted)
            }
            Reconciliation::Unanswered {
                conversation_id,
                message_ids,
                action,
            } => {
                ensure!(
                    result["conversation"]["conversation_id"] == *conversation_id,
                    "unanswered readback belongs to another conversation"
                );
                let local_owner = result["conversation"]["owner"] == op.snapshot.target_node;
                // Bounded pages may omit jobs. Missing records are never evidence of success.
                let jobs = result["scheduler"]["jobs"].as_array();
                (local_owner
                    && jobs.is_some_and(|jobs| {
                        message_ids.iter().all(|message_id| {
                            jobs.iter().any(|job| {
                                job["trigger"] == format!("message:{message_id}")
                                    && unanswered_state_matches(action, &job["state"]["state"])
                            })
                        })
                    }))
                .then_some(OperationState::Accepted)
            }
            Reconciliation::StopReply {
                conversation_id,
                trigger,
            } => {
                ensure!(
                    result["conversation"]["conversation_id"] == *conversation_id,
                    "stop readback belongs to another conversation"
                );
                result["scheduler"]["jobs"]
                    .as_array()
                    .and_then(|jobs| jobs.iter().find(|job| job["trigger"] == *trigger))
                    .filter(|job| terminal_reply(&job["state"]))
                    .map(|_| OperationState::Accepted)
            }
            Reconciliation::StopWork {
                conversation_id,
                work_id,
            } => {
                ensure!(
                    result["work"]["work_id"] == *work_id
                        && result["work"]["conversation_id"] == *conversation_id,
                    "stop readback belongs to another work"
                );
                matches!(
                    result["work"]["outcome"].as_str(),
                    Some("completed" | "failed" | "interrupted" | "rejected")
                )
                .then_some(OperationState::Accepted)
            }
            Reconciliation::DeliveryBatch { .. }
            | Reconciliation::DeliveryFlush { .. }
            | Reconciliation::Manual => None,
        };
        if let Some(state) = state {
            let id = op.snapshot.id;
            self.stored(move |db| db.settle(&id, state, result)).await
        } else {
            Ok(op.snapshot)
        }
    }
    async fn upload(&self, conversation: &str, attachment: &Attachment) -> Result<()> {
        use base64::Engine;
        let reference = attachment.clone();
        let data = self
            .stored(move |db| db.read_attachment(&reference))
            .await?;
        let mut offset = 0usize;
        let mut attempts = 0usize;
        while offset < data.len() {
            self.require_active()?;
            attempts += 1;
            ensure!(
                attempts <= data.len() / 65536 + 3,
                "attachment upload did not advance"
            );
            let end = (offset + 65536).min(data.len());
            let result=self.connection.call("rpc",json!({"method":"upload_attachment","conversation_id":conversation,"hash":attachment.hash,"size":attachment.size,"offset":offset,"data":base64::engine::general_purpose::STANDARD.encode(&data[offset..end])})).await?;
            let next = result["offset"].as_u64().context("upload offset missing")?;
            ensure!(next <= data.len() as u64, "upload offset exceeds content");
            offset = next as usize;
            if result["complete"] == true {
                ensure!(offset == data.len(), "incomplete attachment receipt");
                break;
            }
        }
        Ok(())
    }
    fn attest(&self, scope: &str, body: &Value) -> Result<Value> {
        let payload = vibeface_secure::join::attestation_payload(
            self.network_id(),
            scope,
            &body.to_string(),
        )?;
        Ok(
            json!({"device_id":self.client_id(),"signature":self.key.sign(vibeface_secure::join::ATTESTATION_DOMAIN,&payload)?}),
        )
    }
    fn operation_id(&self, scope: &str, body: &Value) -> Result<String> {
        let mut bytes = vibeface_secure::join::attestation_payload(
            self.network_id(),
            scope,
            &body.to_string(),
        )?;
        bytes.extend_from_slice(self.client_id().as_bytes());
        Ok(hex::encode(Sha256::digest(bytes)))
    }
    fn prepare(&self, action: Action) -> Result<Operation> {
        let upload_scope = match &action {
            Action::Input {
                conversation_id, ..
            } => Some(conversation_id.clone()),
            Action::Workspace { .. } => Some("workspace".into()),
            _ => None,
        };
        let mut id = uuid::Uuid::new_v4().to_string();
        let mut sequence = None;
        let mut revision = None;
        let mut attachments = vec![];
        let mut reconciliation = Reconciliation::Manual;
        let (rpc, method, mut params, lane, signature) = match action {
            Action::Input {
                conversation_id,
                input,
            } => {
                vibeface_protocol::validate_id(&input.message_id).map_err(anyhow::Error::msg)?;
                vibeface_protocol::validate_id(&conversation_id).map_err(anyhow::Error::msg)?;
                ensure!(
                    input.text.len() <= 65536
                        && (!input.text.trim().is_empty() || !input.attachments.is_empty()),
                    "input needs text or an attachment within 65536 bytes"
                );
                ensure!(input.route.sequence > 0, "input sequence must be positive");
                id = input.message_id.clone();
                sequence = Some(input.route.sequence);
                revision = input.route.expected_revision;
                attachments = input.attachments.clone();
                reconciliation = Reconciliation::Input {
                    conversation_id: conversation_id.clone(),
                    message_id: id.clone(),
                    target: input.route.target.clone(),
                };
                let mut body = serde_json::to_value(&input)?;
                body["type"] = json!("input_posted");
                let mut params = serde_json::to_value(&input)?;
                params["conversation_id"] = json!(conversation_id);
                let lane = input_lane(&conversation_id, &input.route.target)?;
                (true, "message", params, lane, Some((conversation_id, body)))
            }
            Action::Workspace { command } => {
                attachments = match &command {
                    WorkspaceCommand::PostChannelMessage { attachments, .. }
                    | WorkspaceCommand::ControlInput {
                        action: InputControl::Edit { attachments, .. },
                        ..
                    } => attachments.clone(),
                    _ => vec![],
                };
                reconciliation = Reconciliation::Workspace;
                id = self.operation_id(
                    "workspace",
                    &json!({"type":"workspace_commanded","command":command}),
                )?;
                revision = serde_json::to_value(&command)?["expected_revision"].as_u64();
                let body = json!({"type":"workspace_commanded","command_id":id,"command":command});
                (
                    true,
                    "workspace_command",
                    json!({"command_id":id,"command":command}),
                    "workspace".into(),
                    Some(("workspace".into(), body)),
                )
            }
            Action::Memory {
                conversation_id,
                memory_id,
                base,
                after,
            } => {
                ensure!(base.epoch == 1, "unsupported memory epoch");
                if let Some(version) = &base.version {
                    ensure!(
                        valid_hash(&json!(version.revision))
                            && valid_hash(&json!(version.source_event_hash)),
                        "memory version must identify exact source hashes"
                    );
                }
                if let Some(text) = &after {
                    ensure!(
                        !text.trim().is_empty() && text.chars().count() <= 500,
                        "a memory must contain 1-500 characters"
                    );
                }
                let body = json!({"type":"memory_controlled","memory_id":memory_id,"base":base,"after":after});
                id = self.operation_id(&conversation_id, &body)?;
                reconciliation = Reconciliation::Memory {
                    conversation_id: conversation_id.clone(),
                    memory_id: memory_id.clone(),
                };
                (
                    true,
                    "control_memory",
                    json!({"conversation_id":conversation_id,"memory_id":memory_id,"base":base,"after":after,"operation_id":id}),
                    format!("memory:{conversation_id}:{memory_id}"),
                    Some((conversation_id, body)),
                )
            }
            Action::Schedule {
                conversation_id,
                schedule_id,
                action,
            } => {
                let body =
                    json!({"type":"schedule_controlled","schedule_id":schedule_id,"action":action});
                (
                    true,
                    "control_schedule",
                    json!({"conversation_id":conversation_id,"schedule_id":schedule_id,"action":action}),
                    format!("schedule:{conversation_id}:{schedule_id}"),
                    Some((conversation_id, body)),
                )
            }
            Action::SetOwner {
                conversation_id,
                scheduler_node,
                epoch,
            } => {
                ensure!(epoch > 0, "owner epoch must be positive");
                vibeface_secure::validate_device_id(&scheduler_node)?;
                let body = json!({"type":"conversation_owner","scheduler_node":scheduler_node,"epoch":epoch});
                id = self.operation_id(&conversation_id, &body)?;
                (
                    true,
                    "set_owner",
                    json!({"conversation_id":conversation_id,"scheduler_node":scheduler_node,"epoch":epoch}),
                    format!("owner:{conversation_id}"),
                    Some((conversation_id, body)),
                )
            }
            Action::DismissWork {
                conversation_id,
                work_id,
            } => {
                let body = json!({"type":"notification_acked","notification_id":work_id,"client_id":"inbox"});
                id = self.operation_id(&conversation_id, &body)?;
                (
                    true,
                    "dismiss_work",
                    json!({"conversation_id":conversation_id,"work_id":work_id}),
                    format!("work:{conversation_id}:{work_id}"),
                    Some((conversation_id, body)),
                )
            }
            Action::DismissQuestion {
                conversation_id,
                question_id,
            } => {
                let body = json!({"type":"notification_acked","notification_id":question_id,"client_id":"inbox-question"});
                id = self.operation_id(&conversation_id, &body)?;
                (
                    true,
                    "dismiss_question",
                    json!({"conversation_id":conversation_id,"question_id":question_id}),
                    format!("question:{question_id}"),
                    Some((conversation_id, body)),
                )
            }
            Action::Unanswered {
                conversation_id,
                message_ids,
                action,
            } => {
                ensure!(
                    !message_ids.is_empty(),
                    "select at least one unanswered message"
                );
                for message_id in &message_ids {
                    vibeface_protocol::validate_id(message_id).map_err(anyhow::Error::msg)?;
                }
                reconciliation = Reconciliation::Unanswered {
                    conversation_id: conversation_id.clone(),
                    message_ids: message_ids.clone(),
                    action: action.clone(),
                };
                let method = match action {
                    UnansweredAction::Reply => "reply_unanswered",
                    UnansweredAction::Dismiss => "dismiss_unanswered",
                };
                (
                    true,
                    method,
                    json!({"conversation_id":conversation_id,"message_ids":message_ids}),
                    format!("unanswered:{conversation_id}"),
                    None,
                )
            }
            Action::LocalAccess { enabled } => (
                false,
                "local_access",
                json!({"enabled":enabled}),
                "local-access".into(),
                None,
            ),
            Action::StopReply {
                conversation_id,
                trigger,
            } => {
                reconciliation = Reconciliation::StopReply {
                    conversation_id: conversation_id.clone(),
                    trigger: trigger.clone(),
                };
                (
                    true,
                    "cancel_manager",
                    json!({"conversation_id":conversation_id,"trigger":trigger}),
                    format!("reply:{conversation_id}:{trigger}"),
                    None,
                )
            }
            Action::StopWork {
                conversation_id,
                work_id,
            } => {
                reconciliation = Reconciliation::StopWork {
                    conversation_id: conversation_id.clone(),
                    work_id: work_id.clone(),
                };
                (
                    true,
                    "interrupt_work",
                    json!({"conversation_id":conversation_id,"work_id":work_id}),
                    format!("work:{conversation_id}:{work_id}"),
                    None,
                )
            }
            Action::Answer {
                conversation_id,
                question_id,
                text,
            } => {
                id = format!("a-{question_id}");
                let body = json!({"type":"message_posted","message_id":id,"role":"user","text":text,"report_results":true,"answers":question_id});
                (
                    true,
                    "answer",
                    json!({"question_id":question_id,"text":text}),
                    format!("answer:{question_id}"),
                    Some((conversation_id, body)),
                )
            }
            Action::CreateBot {
                bot_id,
                conversation_id,
                name,
                instructions,
                scheduler_node,
                project,
            } => {
                let mut body = json!({"type":"bot_created","bot_id":bot_id,"name":name,"instructions":instructions});
                let mut params = json!({"bot_id":bot_id,"conversation_id":conversation_id,"name":name,"instructions":instructions,"scheduler_node":scheduler_node,
                    "owner_attestation":self.attest(&conversation_id,&json!({"type":"conversation_owner","scheduler_node":scheduler_node,"epoch":1}))?});
                if let Some(project) = project {
                    body["project"] = serde_json::to_value(&project)?;
                    params["project"] = serde_json::to_value(project)?;
                }
                (
                    true,
                    "create_bot",
                    params,
                    format!("bot:{conversation_id}"),
                    Some((conversation_id, body)),
                )
            }
            Action::DeleteBot { conversation_id } => (
                true,
                "delete_bot",
                json!({"conversation_id":conversation_id}),
                format!("bot:{conversation_id}"),
                Some((conversation_id, json!({"type":"bot_deleted"}))),
            ),
            Action::SetPrimaryBot { conversation_id } => (
                true,
                "set_primary_bot",
                json!({"conversation_id":conversation_id}),
                "primary".into(),
                Some((
                    "bots".into(),
                    json!({"type":"primary_bot_set","conversation_id":conversation_id}),
                )),
            ),
            Action::SetBotProject {
                conversation_id,
                project,
            } => {
                let body = json!({"type":"bot_project_set","project":project});
                (
                    true,
                    "set_bot_project",
                    json!({"conversation_id":conversation_id,"project":project}),
                    format!("bot:{conversation_id}"),
                    Some((conversation_id, body)),
                )
            }
            Action::SetBotAvatar {
                conversation_id,
                version,
                avatar,
            } => {
                if let Some(avatar) = &avatar {
                    ensure!(
                        [20, 45, 100, 130, 155, 180, 205, 230, 255, 285, 315, 345]
                            .contains(&avatar.hue),
                        "invalid avatar hue"
                    );
                }
                let body = json!({"type":"bot_avatar_set","version":version,"avatar":avatar});
                (
                    true,
                    "set_bot_avatar",
                    json!({"conversation_id":conversation_id,"version":version,"avatar":avatar}),
                    format!("bot:{conversation_id}"),
                    Some((conversation_id, body)),
                )
            }
            Action::NodeSettings(settings) => (
                false,
                "configure_node",
                serde_json::to_value(settings)?,
                "node-settings".into(),
                None,
            ),
            Action::ProviderSettings(settings) => (
                false,
                "configure_provider",
                serde_json::to_value(settings)?,
                "provider-settings".into(),
                None,
            ),
            Action::Relay {
                volunteer,
                listen,
                url,
                rate,
                max_clients,
                max_clients_per_ip,
            } => (
                false,
                "configure_relay",
                json!({"volunteer":volunteer,"listen":listen,"url":url,"rate":rate,"max_clients":max_clients,"max_clients_per_ip":max_clients_per_ip}),
                "relay".into(),
                None,
            ),
            Action::Triage(settings) => {
                let mut value = json!({"default_outlet":settings.default_outlet,"projects":settings.projects,"webhook_url":settings.webhook_url,"scan_codex_sessions":settings.scan_codex_sessions,"codex_sessions":settings.codex_sessions});
                match settings.webhook_secret {
                    SecretChange::Keep => {}
                    SecretChange::Clear => value["webhook_secret"] = Value::Null,
                    SecretChange::Set(secret) => value["webhook_secret"] = json!(secret),
                }
                (false, "configure_triage", value, "triage".into(), None)
            }
            Action::CreateDecisionToken { label } => (
                false,
                "create_decision_token",
                json!({"label":label}),
                "decision-token".into(),
                None,
            ),
            Action::RevokeDecisionToken { token_id } => (
                false,
                "revoke_decision_token",
                json!({"token_id":token_id}),
                "decision-token".into(),
                None,
            ),
            Action::CreateMcpToken { label } => (
                false,
                "create_mcp_token",
                json!({"label":label}),
                "mcp-token".into(),
                None,
            ),
            Action::RevokeMcpToken { token_id } => (
                false,
                "revoke_mcp_token",
                json!({"token_id":token_id}),
                "mcp-token".into(),
                None,
            ),
            Action::DispatchWork {
                conversation_id,
                call_ref,
                title,
                prompt,
                target_node,
                agent,
                cwd,
                model,
                effort,
                continues,
                thread,
                isolation,
            } => {
                let mut payload = json!({
                    "conversation_id": conversation_id,
                    "call_ref": call_ref,
                    "title": title,
                    "prompt": prompt,
                });
                if let Some(v) = target_node {
                    payload["target_node"] = json!(v);
                }
                if let Some(v) = agent {
                    payload["agent"] = json!(v);
                }
                if let Some(v) = cwd {
                    payload["cwd"] = json!(v);
                }
                if let Some(v) = model {
                    payload["model"] = json!(v);
                }
                if let Some(v) = effort {
                    payload["effort"] = json!(v);
                }
                if let Some(v) = continues {
                    payload["continues"] = json!(v);
                }
                if let Some(v) = thread {
                    payload["thread"] = json!(v);
                }
                if let Some(v) = isolation {
                    payload["isolation"] = json!(v);
                }
                (
                    true,
                    "dispatch_work",
                    payload,
                    format!("dispatch:{conversation_id}:{call_ref}"),
                    None,
                )
            }
            Action::ConfirmWritable => (
                false,
                "confirm_writable",
                json!({}),
                "node-write-status".into(),
                None,
            ),
            Action::AckNotification {
                conversation_id,
                notification_id,
            } => {
                let body = json!({"type":"notification_acked","notification_id":notification_id,"client_id":self.client_id()});
                (
                    true,
                    "ack",
                    json!({"notification_id":notification_id}),
                    format!("notification:{notification_id}"),
                    Some((conversation_id, body)),
                )
            }
            Action::ResolveCheck {
                conversation_id,
                check_id,
                work_id,
                outcome,
                note,
            } => {
                let note = note.trim().to_owned();
                let signature = if check_id.starts_with("work:") {
                    let work_id = work_id.context("work ID required for work resolution")?;
                    ensure!(
                        check_id == format!("work:{work_id}"),
                        "check does not identify this work"
                    );
                    let outcome = outcome.as_ref().context("work outcome required")?;
                    Some((
                        conversation_id.clone(),
                        json!({"type":"work_finished","work_id":work_id,"outcome":outcome,"result_text":note}),
                    ))
                } else {
                    None
                };
                (
                    true,
                    "resolve",
                    json!({"conversation_id":conversation_id,"check_id":check_id,"outcome":outcome,"note":note}),
                    format!("check:{conversation_id}:{check_id}"),
                    signature,
                )
            }
            Action::TestWebhook => (
                false,
                "test_webhook",
                json!({}),
                "webhook-test".into(),
                None,
            ),
            Action::Delivery(action) => {
                let params = match action {
                    DeliveryAction::Configure {
                        enabled,
                        charity_enabled,
                        paid_enabled,
                    } => {
                        json!({"op":"configure","enabled":enabled,"charity_enabled":charity_enabled,"paid_enabled":paid_enabled})
                    }
                    DeliveryAction::Prepare(prepare) => {
                        validate_new_delivery_prepare(&prepare)?;
                        id = format!("prepare-{}", prepare.intent_id);
                        serde_json::to_value(DeliveryWireAction::Prepare(prepare))?
                    }
                    DeliveryAction::Confirm { intent_id } => {
                        id = format!("confirm-{intent_id}");
                        json!({"op":"confirm","intent_id":intent_id})
                    }
                    DeliveryAction::Accept { order_id } => {
                        id = format!("accept-{order_id}");
                        json!({"op":"accept","order_id":order_id})
                    }
                    DeliveryAction::Reconcile { order_id } => {
                        json!({"op":"reconcile","order_id":order_id})
                    }
                    DeliveryAction::ConfirmBatch { intent_ids } => {
                        let ids = canonical_delivery_pair(intent_ids, true)?;
                        reconciliation = Reconciliation::DeliveryBatch {
                            kind: crate::outbox::DeliveryBatchKind::Confirm,
                            ids: ids.clone(),
                            binding: None,
                        };
                        let params = json!({"op":"confirm_batch","intent_ids":ids});
                        id = self.operation_id(
                            "delivery",
                            &json!({"type":"delivery_confirm_batch","target_node":self.target,"request":params}),
                        )?;
                        params
                    }
                    DeliveryAction::AcceptBatch { order_ids } => {
                        let ids = canonical_delivery_pair(order_ids, false)?;
                        reconciliation = Reconciliation::DeliveryBatch {
                            kind: crate::outbox::DeliveryBatchKind::Accept,
                            ids: ids.clone(),
                            binding: None,
                        };
                        let params = json!({"op":"accept_batch","order_ids":ids});
                        id = self.operation_id(
                            "delivery",
                            &json!({"type":"delivery_accept_batch","target_node":self.target,"request":params}),
                        )?;
                        params
                    }
                    DeliveryAction::FlushBudget(DeliveryFlushIntent {
                        budget_id,
                        batch_id,
                    }) => {
                        vibeface_secure::membership::validate_hash(&budget_id)?;
                        vibeface_secure::membership::validate_hash(&batch_id)?;
                        id = self.operation_id("delivery", &json!({"type":"delivery_flush_budget","target_node":self.target,"budget_id":budget_id,"batch_id":batch_id}))?;
                        reconciliation = Reconciliation::DeliveryFlush {
                            budget_id: budget_id.clone(),
                            batch_id,
                            binding: None,
                        };
                        serde_json::to_value(DeliveryWireAction::FlushBudget(
                            DeliveryBudgetFlush { budget_id },
                        ))?
                    }
                };
                if !matches!(
                    params["op"].as_str(),
                    Some("configure" | "confirm_batch" | "accept_batch" | "flush_budget")
                ) {
                    reconciliation = Reconciliation::Delivery {
                        intent_id: params["intent_id"].as_str().map(str::to_owned),
                        order_id: params["order_id"].as_str().map(str::to_owned),
                        operation: params["op"].as_str().unwrap_or_default().into(),
                    };
                }
                (false, "delivery", params, "delivery".into(), None)
            }
        };
        if let Some((scope, body)) = signature {
            params["attestation"] = self.attest(&scope, &body)?;
            if matches!(reconciliation, Reconciliation::Manual) {
                reconciliation = Reconciliation::Signed {
                    scope_id: scope,
                    body,
                    attestation: params["attestation"].clone(),
                };
            }
        }
        let lane = if !rpc && method != "delivery" {
            format!("node:{}:{lane}", self.target)
        } else {
            lane
        };
        let method = if rpc {
            params["method"] = json!(method);
            "rpc"
        } else {
            method
        };
        let request = json!({"id":id,"method":method,"params":params});
        if let Some(kind) = crate::settings::kind(&request) {
            reconciliation = Reconciliation::Settings { kind };
        }
        let bytes = serde_json::to_vec(&request)?;
        Ok(Operation {
            snapshot: OperationSnapshot {
                id,
                network_id: self.network_id().into(),
                client_id: self.client_id().into(),
                target_node: self.target.clone(),
                state: OperationState::Prepared,
                sequence,
                result: None,
            },
            lane,
            expected_revision: revision,
            bytes,
            reconciliation,
            attachments,
            upload_scope,
            prerequisites: vec![],
            input: None,
        })
    }
}

fn unanswered_state_matches(action: &UnansweredAction, state: &Value) -> bool {
    match action {
        UnansweredAction::Dismiss => state == "cancelled",
        UnansweredAction::Reply => matches!(
            state.as_str(),
            Some(
                "queued"
                    | "steering"
                    | "steered"
                    | "claimed"
                    | "running"
                    | "cancelling"
                    | "reconciling"
                    | "completed"
                    | "failed"
                    | "interrupted"
            )
        ),
    }
}

fn validate_unanswered_result(op: &Operation, result: &Value) -> Result<Option<OperationState>> {
    let Reconciliation::Unanswered {
        conversation_id,
        message_ids,
        action,
    } = &op.reconciliation
    else {
        anyhow::bail!("unanswered operation is missing its original selection");
    };
    let expected: std::collections::BTreeSet<_> = message_ids
        .iter()
        .map(|id| format!("message:{id}"))
        .collect();
    let receipts = result["receipts"]
        .as_array()
        .context("unanswered acknowledgement omitted receipts")?;
    let mut observed = std::collections::BTreeSet::new();
    let mut states_match = true;
    for receipt in receipts {
        ensure!(
            receipt["network_id"] == op.snapshot.network_id
                && receipt["conversation_id"] == *conversation_id,
            "unanswered receipt belongs to another network or conversation"
        );
        let trigger = receipt["trigger"]
            .as_str()
            .context("unanswered receipt trigger missing")?;
        ensure!(
            expected.contains(trigger),
            "unanswered receipt identifies an unselected message"
        );
        ensure!(
            observed.insert(trigger.to_owned()),
            "duplicate unanswered receipt"
        );
        ensure!(
            receipt["state"].is_string(),
            "unanswered receipt state missing"
        );
        states_match &= unanswered_state_matches(action, &receipt["state"]);
    }
    Ok(
        (!expected.is_empty() && observed == expected && states_match)
            .then_some(OperationState::Accepted),
    )
}

fn validate_result(op: &Operation, result: &Value) -> Result<Option<OperationState>> {
    let request: Value = serde_json::from_slice(&op.bytes)?;
    if request["method"] == "delivery" {
        match request["params"]["op"].as_str() {
            Some("prepare") => {
                validate_delivery_prepare(&request["params"], result)?;
                ensure!(
                    result["role"] == "sender" && result["source_peer"] == op.snapshot.target_node,
                    "prepared order belongs to another sender Node"
                );
            }
            Some("confirm_batch" | "accept_batch") => {
                let Reconciliation::DeliveryBatch {
                    binding: Some(binding),
                    ..
                } = &op.reconciliation
                else {
                    anyhow::bail!("protected batch was not bound before admission");
                };
                validate_delivery_batch_orders(
                    binding,
                    result["orders"]
                        .as_array()
                        .context("batch acknowledgement omitted orders")?,
                )?;
            }
            Some("flush_budget") => {
                ensure!(
                    result["budget_id"] == request["params"]["budget_id"]
                        && result["queued"] == true,
                    "flush admission is unconfirmed"
                );
            }
            Some("confirm") => ensure!(
                result["intent_id"] == request["params"]["intent_id"],
                "delivery confirmation identity mismatch"
            ),
            Some("accept" | "reconcile") => ensure!(
                result["order_id"] == request["params"]["order_id"],
                "delivery receipt identity mismatch"
            ),
            _ => {}
        }
    }
    let method = request["params"]["method"].as_str().unwrap_or_default();
    match method {
        "reply_unanswered" | "dismiss_unanswered" => validate_unanswered_result(op, result),
        "cancel_manager" => {
            if result["unconfirmed"] == true {
                return Ok(None);
            }
            ensure!(
                result["job"]["trigger"] == request["params"]["trigger"]
                    && result["job"]["conversation_id"] == request["params"]["conversation_id"],
                "stop receipt identifies another reply"
            );
            Ok((result["cancel_requested"] == true
                || terminal_reply(&result["job"]["state"]["state"]))
            .then_some(OperationState::Accepted))
        }
        "interrupt_work" => {
            ensure!(
                result["work_id"] == request["params"]["work_id"],
                "stop receipt identifies another work"
            );
            Ok((result["interrupt_requested"] == true
                || result["confirmed"] == true
                || result["admission"]["state"] == "owner_accepted")
                .then_some(OperationState::Accepted))
        }
        "message" => {
            ensure!(
                result["message_id"] == op.snapshot.id,
                "input response has another message ID"
            );
            if result["accepted"] == true {
                Ok(Some(OperationState::Accepted))
            } else if result["stored"] == false && result["code"] == "input_not_saved" {
                Ok(Some(OperationState::Rejected))
            } else {
                Ok(None)
            }
        }
        "workspace_command" => {
            ensure!(
                result["command_id"] == op.snapshot.id,
                "workspace response has another command ID"
            );
            if result["stored"] == false && result["code"] == "workspace_command_not_saved" {
                Ok(Some(OperationState::Rejected))
            } else if valid_hash(&result["event_hash"]) {
                Ok(Some(OperationState::Accepted))
            } else {
                Ok(None)
            }
        }
        "control_memory" => {
            ensure!(
                result["operation_id"] == op.snapshot.id,
                "memory response has another operation ID"
            );
            if !result["current"].is_null() {
                validate_memory_state(
                    &result["current"],
                    request["params"]["memory_id"]
                        .as_str()
                        .context("memory ID missing")?,
                )?;
            }
            match result["state"].as_str() {
                Some("applied" | "already_recorded") => {
                    ensure!(
                        result["current"]["metadata"]["revision"] == op.snapshot.id,
                        "memory receipt does not prove original revision"
                    );
                    Ok(Some(OperationState::Accepted))
                }
                Some("superseded") => {
                    ensure!(
                        result["current"]["metadata"]["revision"] != op.snapshot.id,
                        "superseded receipt still names original revision"
                    );
                    Ok(Some(OperationState::Rejected))
                }
                Some("conflict") => Ok(Some(OperationState::Rejected)),
                _ => Ok(None),
            }
        }
        _ => {
            ensure!(result.is_object(), "mutation result must be an object");
            Ok(Some(OperationState::Accepted))
        }
    }
}

impl ReadRequest {
    fn wire(self) -> (bool, &'static str, Value) {
        match self {
            Self::ConversationHistory(request) => (
                true,
                "conversation_history",
                serde_json::to_value(request).expect("history request contains only wire fields"),
            ),
            Self::WriteState => (false, "write_state", json!({})),
            Self::Home => (true, "bots", json!({})),
            Self::Conversation { conversation_id } => (
                true,
                "conversation",
                json!({"conversation_id":conversation_id}),
            ),
            Self::Workspace => (true, "workspace_state", json!({})),
            Self::WorkspaceHistory {
                channel_id,
                task_id,
                cursor,
                limit,
            } => {
                let mut params = json!({"limit":limit});
                if let Some(id) = channel_id {
                    params["channel_id"] = json!(id);
                }
                if let Some(id) = task_id {
                    params["task_id"] = json!(id);
                }
                if let Some(cursor) = cursor {
                    params["cursor"] = json!(cursor);
                }
                (true, "workspace_history", params)
            }
            Self::MessageSearch(request) => (
                true,
                "message_search",
                serde_json::to_value(request).expect("search request contains only wire fields"),
            ),
            Self::Nodes => (true, "nodes", json!({})),
            Self::NodeSettings => (false, "node_settings", json!({})),
            Self::Logs => (false, "logs", json!({})),
            Self::LogsFiltered(filter) => (
                false,
                "logs",
                serde_json::to_value(filter).expect("log filter contains only serializable fields"),
            ),
            Self::Diagnostics => (false, "diagnostics", json!({})),
            Self::DiagnosticsFiltered { since_ms, until_ms } => (
                false,
                "diagnostics",
                json!({"since_ms":since_ms,"until_ms":until_ms}),
            ),
            Self::OpenWorks => (true, "open_works", json!({})),
            Self::SessionDigests => (true, "session_digests", json!({})),
            Self::ShareLink => (false, "share_link", json!({})),
            Self::TestCodexAppServer => (false, "test_codex_app_server", json!({})),
            Self::Questions => (true, "questions", json!({})),
            Self::Notifications => (true, "notifications", json!({})),
            Self::NotificationRecord {
                notification_id,
                conversation_id,
                ..
            } => (
                true,
                "notifications",
                json!({"notification_id":notification_id,"conversation_id":conversation_id}),
            ),
            Self::RelaySettings => (false, "relay_settings", json!({})),
            Self::TriageSettings => (false, "triage_settings", json!({})),
            Self::McpTokens => (false, "mcp_tokens", json!({})),
            Self::ProviderModels { provider } => {
                (false, "provider_models", json!({"provider":provider}))
            }
            Self::ProviderProbe { provider } => {
                (false, "provider_probe", json!({"provider":provider}))
            }
            Self::Memory {
                conversation_id,
                memory_id,
            } => (
                true,
                "memory_state",
                json!({"conversation_id":conversation_id,"memory_id":memory_id}),
            ),
            Self::Work {
                conversation_id,
                work_id,
            } => (
                true,
                "work_detail",
                json!({"conversation_id":conversation_id,"work_id":work_id}),
            ),
            Self::Context {
                conversation_id,
                target,
            } => (
                true,
                "scope_context",
                json!({"conversation_id":conversation_id,"target":target}),
            ),
            Self::Artifact {
                conversation_id,
                blob_hash,
                offset,
                limit,
            } => (
                true,
                "read_artifact",
                json!({"conversation_id":conversation_id,"blob_hash":blob_hash,"offset":offset,"limit":limit}),
            ),
            Self::ArtifactBytes {
                conversation_id,
                blob_hash,
                offset,
            } => (
                true,
                "read_artifact",
                json!({"conversation_id":conversation_id,"blob_hash":blob_hash,"offset":offset,"binary":true}),
            ),
            Self::Delivery(read) => (
                false,
                "delivery",
                match read {
                    DeliveryRead::Status => json!({"op":"status"}),
                    DeliveryRead::List => json!({"op":"list"}),
                    DeliveryRead::Providers => json!({"op":"providers"}),
                    DeliveryRead::Budgets => json!({"op":"budgets"}),
                    DeliveryRead::Get { order_id } => json!({"op":"get","order_id":order_id}),
                    DeliveryRead::FindIntent { intent_id } => {
                        json!({"op":"find_intent","intent_id":intent_id})
                    }
                    DeliveryRead::Read { order_id } => json!({"op":"read","order_id":order_id}),
                },
            ),
        }
    }
}

fn valid_hash(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f')))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{receive, send, server};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use vibeface_secure::{
        Identity,
        membership::{Genesis, Member, NetworkState},
    };

    fn claim_fixture() -> Result<(Arc<Mutex<Outbox>>, String, PathBuf)> {
        let dir = std::env::temp_dir().join(format!("claim-guard-{}", uuid::Uuid::new_v4()));
        let mut outbox = Outbox::open(&dir, "n", "c")?;
        let id = "claim-guard-operation".to_owned();
        let operation = Operation {
            snapshot: OperationSnapshot {
                id: id.clone(),
                network_id: "n".into(),
                client_id: "c".into(),
                target_node: "node".into(),
                state: OperationState::Prepared,
                sequence: None,
                result: None,
            },
            lane: "lane".into(),
            expected_revision: None,
            bytes: br#"{"method":"rpc","params":{}}"#.to_vec(),
            reconciliation: Reconciliation::Manual,
            attachments: vec![],
            upload_scope: None,
            prerequisites: vec![],
            input: None,
        };
        outbox.prepare(&operation)?;
        outbox.claim(&id)?;
        Ok((Arc::new(Mutex::new(outbox)), id, dir))
    }

    #[test]
    fn claim_guard_releases_after_bind_error() -> Result<()> {
        let (outbox, id, dir) = claim_fixture()?;
        {
            let guard = ClaimGuard {
                outbox: outbox.clone(),
                id: id.clone(),
                armed: true,
            };
            let bind_result: Result<()> = Err(anyhow::anyhow!("bind failed"));
            assert!(bind_result.is_err());
            drop(guard);
        }
        assert_eq!(
            outbox.lock().unwrap().get(&id)?.snapshot.state,
            OperationState::Prepared
        );
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn claim_guard_releases_after_begin_failure() -> Result<()> {
        let (outbox, id, dir) = claim_fixture()?;
        {
            let guard = ClaimGuard {
                outbox: outbox.clone(),
                id: id.clone(),
                armed: true,
            };
            let mut db = outbox.lock().unwrap();
            assert!(db.begin("missing-operation").is_err());
            drop(db);
            drop(guard);
        }
        assert_eq!(
            outbox.lock().unwrap().get(&id)?.snapshot.state,
            OperationState::Prepared
        );
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn dropping_send_future_releases_claim() -> Result<()> {
        let (outbox, id, dir) = claim_fixture()?;
        let task_outbox = outbox.clone();
        let task_id = id.clone();
        let task = tokio::spawn(async move {
            let _guard = ClaimGuard {
                outbox: task_outbox,
                id: task_id,
                armed: true,
            };
            tokio::task::yield_now().await;
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        task.abort();
        let _ = task.await;
        assert_eq!(
            outbox.lock().unwrap().get(&id)?.snapshot.state,
            OperationState::Prepared
        );
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn released_claim_continues_same_lane_once() -> Result<()> {
        let (outbox, id, dir) = claim_fixture()?;
        {
            let guard = ClaimGuard {
                outbox: outbox.clone(),
                id: id.clone(),
                armed: true,
            };
            drop(guard);
        }
        let mut db = outbox.lock().unwrap();
        assert_eq!(db.claim(&id)?.snapshot.state, OperationState::Sending);
        assert!(db.claim(&id).is_err());
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn workspace_history_and_message_search_preserve_typed_scope_and_cursor_on_wire() -> Result<()>
    {
        let history: ReadRequest = serde_json::from_value(
            json!({"type":"workspace_history","channel_id":"channel","task_id":"task","cursor":"older","limit":2}),
        )?;
        let (rpc, method, params) = history.wire();
        assert!(rpc);
        assert_eq!(method, "workspace_history");
        assert_eq!(
            params,
            json!({"channel_id":"channel","task_id":"task","cursor":"older","limit":2})
        );
        let search: ReadRequest = serde_json::from_value(
            json!({"type":"message_search","scope":{"kind":"task","task_id":"task"},"query":"中文 %_","cursor":"older","limit":2}),
        )?;
        let (rpc, method, params) = search.wire();
        assert!(rpc);
        assert_eq!(method, "message_search");
        assert_eq!(
            params,
            json!({"scope":{"kind":"task","task_id":"task"},"query":"中文 %_","cursor":"older","limit":2})
        );
        assert!(serde_json::from_value::<ReadRequest>(json!({"type":"message_search","scope":{"kind":"task","task_id":"task","bot_id":"other"},"query":"x"})).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn lost_receipt_and_restart_query_the_original_operation_without_duplicate_effect()
    -> Result<()> {
        let dir = std::env::temp_dir().join(format!("native-restart-{}", uuid::Uuid::new_v4()));
        let mut key = ClientKey::create(&dir.join("key"), "controlled fixture password")?;
        let node = Identity::generate()?;
        let node_secret = node.secret_hex();
        let genesis = Genesis::create(
            &Identity::generate()?,
            Member::client(&key.identity, "fixture", true)?,
            Member::node(&node, "fixture-node")?,
        )?;
        let network = genesis.network_id.clone();
        let state = NetworkState::new(genesis)?;
        let fixture_client_id = key.device_id().to_owned();
        let effects = Arc::new(AtomicUsize::new(0));
        let input = InputRequest {
            message_id: "original-message".into(),
            route: InputRoute {
                target: InputTarget::BotMain {
                    bot_id: "bot".into(),
                },
                intent: InputIntent::Continue,
                sequence: 1,
                expected_revision: None,
            },
            text: "controlled input".into(),
            attachments: vec![],
            report_results: true,
            quotes: None,
        };
        for cycle in 0..2 {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let origin = format!("http://{}", listener.local_addr()?);
            let entry = crate::Entry {
                origin,
                node_id: node.device_id(),
            };
            key.remember(&network, entry.clone())?;
            let fixture_node = Identity::from_secret_hex(&node_secret)?;
            let fixture_state = state.clone();
            let counter = effects.clone();
            let fixture_input = input.clone();
            let fixture_client_id = fixture_client_id.clone();
            let task = tokio::spawn(async move {
                let (mut socket, mut channel) = server(&listener, &fixture_node).await?;
                loop {
                    let request = receive(&mut socket, &mut channel).await?;
                    let result = match request["method"].as_str() {
                        Some("authenticate") => {
                            json!({"network_id":fixture_state.genesis.network_id,"principal":{"source":"membership","device_id":fixture_client_id,"can_manage":true}})
                        }
                        Some("subscribe") => {
                            json!({"subscribed":true,"vector":{},"replay":"none","notices":{"boot":"fixture","n":0}})
                        }
                        Some("write_state") => json!({"state":"writable"}),
                        Some("directory") => {
                            json!({"state":fixture_state,"now_ms":vibeface_protocol::now_ms()})
                        }
                        Some("rpc") => match request["params"]["method"].as_str() {
                            Some("message") => {
                                counter.fetch_add(1, Ordering::SeqCst);
                                socket.close(None).await?;
                                break;
                            }
                            Some("input_receipt") => {
                                json!({"message_id":fixture_input.message_id,"target":fixture_input.route.target,"stage":"entry_accepted","retry_safe":false,"control_event":null,"actual_turn_id":null,"reason":null})
                            }
                            Some("signed_receipt") => {
                                json!({"network_id":fixture_state.genesis.network_id,"client_id":fixture_client_id,"scope_id":"chat","receipt":"recorded","event_hash":"a".repeat(64)})
                            }
                            _ => anyhow::bail!("unexpected fixture RPC"),
                        },
                        _ => anyhow::bail!("unexpected fixture method"),
                    };
                    send(
                        &mut socket,
                        &mut channel,
                        json!({"id":request["id"],"result":result}),
                    )
                    .await?;
                    if request["params"]["method"] == "signed_receipt" {
                        break;
                    }
                }
                Ok::<_, anyhow::Error>(())
            });
            let reopened = Arc::new(ClientKey::open(
                &dir.join("key"),
                "controlled fixture password",
            )?);
            let client =
                Client::open(reopened, Endpoint::Gateway(entry), dir.join("outbox")).await?;
            let snapshot = client
                .submit(Action::Input {
                    conversation_id: "chat".into(),
                    input: input.clone(),
                })
                .await?;
            assert_eq!(snapshot.state, OperationState::Unknown);
            if cycle == 1 {
                let receipt = client.reconcile("original-message").await?;
                assert_eq!(receipt.state, OperationState::Accepted);
            }
            drop(client);
            task.await??;
        }
        assert_eq!(effects.load(Ordering::SeqCst), 1);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
    #[test]
    fn malformed_or_mismatched_receipts_never_settle_writes() -> Result<()> {
        let operation = Operation {
            snapshot: OperationSnapshot {
                id: "message-1".into(),
                network_id: "n".into(),
                client_id: "c".into(),
                target_node: "t".into(),
                state: OperationState::Unknown,
                sequence: Some(1),
                result: None,
            },
            lane: "chat".into(),
            expected_revision: None,
            bytes: serde_json::to_vec(&json!({"params":{"method":"message"}}))?,
            reconciliation: Reconciliation::Manual,
            attachments: vec![],
            upload_scope: None,
            prerequisites: vec![],
            input: None,
        };
        assert!(
            validate_result(
                &operation,
                &json!({"accepted":true,"message_id":"different"})
            )
            .is_err()
        );
        assert_eq!(
            validate_result(
                &operation,
                &json!({"accepted":false,"message_id":"message-1"})
            )?,
            None
        );
        assert_eq!(
            validate_result(
                &operation,
                &json!({"accepted":true,"message_id":"message-1"})
            )?,
            Some(OperationState::Accepted)
        );
        Ok(())
    }
}

fn canonical_delivery_pair(mut ids: [String; 2], intents: bool) -> Result<[String; 2]> {
    for id in &ids {
        if intents {
            ensure!(
                uuid::Uuid::parse_str(id)?.to_string() == *id,
                "delivery intent must be a canonical UUID"
            );
        } else {
            vibeface_secure::membership::validate_hash(id)?;
        }
    }
    ensure!(
        ids[0] != ids[1],
        "a protected batch needs two distinct original IDs"
    );
    ids.sort();
    Ok(ids)
}
fn canonical_address(value: &str) -> Result<String> {
    let bytes = value
        .strip_prefix("0x")
        .context("delivery address must have a 0x prefix")?;
    ensure!(
        bytes.len() == 40 && bytes.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "invalid delivery address"
    );
    Ok(value.to_ascii_lowercase())
}
fn canonical_budget_batch(mut batch: DeliveryBudgetBatch) -> Result<DeliveryBudgetBatch> {
    vibeface_secure::membership::validate_hash(&batch.budget_id)?;
    vibeface_secure::membership::validate_hash(&batch.provider_peer)?;
    batch.payer = canonical_address(&batch.payer)?;
    batch.payee = canonical_address(&batch.payee)?;
    batch.asset = canonical_address(&batch.asset)?;
    ensure!(
        batch.payer != batch.payee,
        "payer and provider wallet must be distinct"
    );
    for window in &batch.ready_windows {
        vibeface_secure::membership::validate_hash(&window.order_id)?;
        ensure!(
            window.index < 2,
            "protected window exceeds the Node profile"
        );
    }
    batch.ready_windows.sort();
    ensure!(
        !batch
            .ready_windows
            .windows(2)
            .any(|pair| pair[0] == pair[1]),
        "duplicate ready window"
    );
    Ok(batch)
}
fn decode_delivery_prepare(params: &Value) -> Result<DeliveryPrepare> {
    let DeliveryWireAction::Prepare(prepare) =
        DeliveryWireAction::deserialize(params).context("invalid delivery prepare request")?
    else {
        anyhow::bail!("expected a delivery prepare request");
    };
    Ok(prepare)
}

fn validate_new_delivery_prepare(prepare: &DeliveryPrepare) -> Result<()> {
    uuid::Uuid::parse_str(&prepare.intent_id)?;
    Amount::from_decimal_str(&prepare.max_service_amount)
        .context("invalid delivery service cap")?;
    Amount::from_decimal_str(&prepare.max_gas_amount).context("invalid delivery gas cap")?;
    ensure!(
        matches!(&prepare.acceptance, DeliveryAcceptance::Recoverable),
        "new deliveries support recoverable acceptance only"
    );
    match &prepare.mode {
        DeliveryMode::Paid => vibeface_secure::membership::validate_hash(
            prepare
                .budget_id
                .as_deref()
                .context("paid preparation requires an existing protected budget")?,
        )?,
        DeliveryMode::Charity => ensure!(
            prepare.budget_id.is_none(),
            "charity preparation cannot use a budget"
        ),
    }
    Ok(())
}
fn delivery_text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .context("delivery binding field missing")
}
fn delivery_authorization(order: &Value) -> Result<Value> {
    let mut authorization = serde_json::Map::new();
    for key in [
        "order_id",
        "intent_id",
        "role",
        "mode",
        "acceptance",
        "source_peer",
        "receiver_peer",
        "provider_peer",
        "name",
        "bytes",
        "sha256",
        "deadlines",
    ] {
        authorization.insert(
            key.into(),
            order
                .get(key)
                .cloned()
                .context("delivery order omitted an original term")?,
        );
    }
    let payment = order
        .get("payment")
        .context("delivery payment binding missing")?;
    let mut fixed = serde_json::Map::new();
    for key in [
        "chain_id",
        "asset",
        "payer",
        "provider_wallet",
        "delivery_fee",
        "reservation_fee",
        "priority_fee",
        "total",
        "gas_cap",
        "budget_id",
    ] {
        fixed.insert(
            key.into(),
            payment
                .get(key)
                .cloned()
                .context("delivery payment omitted an original term")?,
        );
    }
    for field in [
        "delivery_fee",
        "reservation_fee",
        "priority_fee",
        "total",
        "gas_cap",
    ] {
        let amount = delivery_text(payment, field)?;
        Amount::from_decimal_str(amount).with_context(|| format!("invalid protected {field}"))?;
    }
    ensure!(
        order["bytes"].as_u64().is_some(),
        "invalid delivery byte size"
    );
    vibeface_secure::membership::validate_hash(delivery_text(order, "sha256")?)?;
    authorization.insert("payment".into(), Value::Object(fixed));
    let windows = order["windows"]
        .as_array()
        .context("delivery windows missing")?;
    ensure!(
        windows.len() == 1 && windows[0]["index"] == 0,
        "a two-order batch requires one window per order"
    );
    authorization.insert("windows".into(), json!([{"index":0,"bytes":windows[0].get("bytes").context("delivery window size missing")?}]));
    Ok(Value::Object(authorization))
}
#[derive(PartialEq, Eq)]
struct DeliveryBatchTerms {
    budget_id: String,
    provider_peer: String,
    payer: String,
    payee: String,
    asset: String,
    chain_id: String,
}
fn delivery_batch_binding(
    kind: crate::outbox::DeliveryBatchKind,
    ids: &[String; 2],
    orders: &[Value; 2],
    target: &str,
) -> Result<crate::outbox::DeliveryBatchBinding> {
    use crate::outbox::DeliveryBatchKind;
    let mut fixed = Vec::new();
    let mut binding: Option<DeliveryBatchTerms> = None;
    for (id, order) in ids.iter().zip(orders) {
        let payment = &order["payment"];
        for peer in ["source_peer", "receiver_peer", "provider_peer"] {
            vibeface_secure::membership::validate_hash(delivery_text(order, peer)?)?;
        }
        let order_id = delivery_text(order, "order_id")?;
        vibeface_secure::membership::validate_hash(order_id)?;
        let intent = delivery_text(order, "intent_id")?;
        uuid::Uuid::parse_str(intent)?;
        ensure!(
            order["mode"] == "paid" && order["acceptance"] == "recoverable",
            "protected batches require recoverable paid orders"
        );
        match kind {
            DeliveryBatchKind::Confirm => ensure!(
                intent == id && order["role"] == "sender" && order["source_peer"] == target,
                "confirmation batch belongs to another sender or intent"
            ),
            DeliveryBatchKind::Accept => ensure!(
                order_id == id && order["role"] == "receiver" && order["receiver_peer"] == target,
                "acceptance batch belongs to another receiver or order"
            ),
        }
        let budget = delivery_text(payment, "budget_id")?.to_owned();
        vibeface_secure::membership::validate_hash(&budget)?;
        let provider = delivery_text(order, "provider_peer")?.to_owned();
        vibeface_secure::membership::validate_hash(&provider)?;
        let terms = DeliveryBatchTerms {
            budget_id: budget,
            provider_peer: provider,
            payer: canonical_address(delivery_text(payment, "payer")?)?,
            payee: canonical_address(delivery_text(payment, "provider_wallet")?)?,
            asset: canonical_address(delivery_text(payment, "asset")?)?,
            chain_id: delivery_text(payment, "chain_id")?.to_owned(),
        };
        if let Some(first) = &binding {
            ensure!(
                first == &terms,
                "batch orders do not share their fixed budget, provider, payer and asset"
            );
        } else {
            binding = Some(terms);
        }
        fixed.push(delivery_authorization(order)?);
    }
    ensure!(
        orders[0]["order_id"] != orders[1]["order_id"]
            && orders[0]["intent_id"] != orders[1]["intent_id"],
        "batch members are duplicated"
    );
    let DeliveryBatchTerms {
        budget_id,
        provider_peer,
        payer,
        payee,
        asset,
        chain_id,
    } = binding.context("delivery batch is empty")?;
    Ok(crate::outbox::DeliveryBatchBinding {
        budget_id,
        provider_peer,
        payer,
        payee,
        asset,
        chain_id,
        orders: fixed
            .try_into()
            .map_err(|_| anyhow::anyhow!("delivery batch must have exactly two members"))?,
    })
}
fn validate_delivery_batch_orders(
    binding: &crate::outbox::DeliveryBatchBinding,
    orders: &[Value],
) -> Result<()> {
    ensure!(
        orders.len() == 2,
        "batch response must contain both original orders"
    );
    let mut seen = std::collections::BTreeSet::new();
    for order in orders {
        let id = delivery_text(order, "order_id")?;
        ensure!(seen.insert(id), "batch response duplicated an order");
        let expected = binding
            .orders
            .iter()
            .find(|expected| expected["order_id"] == id)
            .context("batch response identifies a foreign order")?;
        ensure!(
            delivery_authorization(order)? == *expected,
            "batch response changed original authorization terms"
        );
    }
    Ok(())
}

impl Client {
    async fn bind_delivery_effect(&self, operation: Operation) -> Result<Operation> {
        use crate::outbox::DeliveryBatchKind;
        if matches!(
            &operation.reconciliation,
            Reconciliation::DeliveryBatch { .. } | Reconciliation::DeliveryFlush { .. }
        ) {
            ensure!(
                operation.snapshot.network_id == self.network_id()
                    && operation.snapshot.client_id == self.client_id()
                    && operation.snapshot.target_node == self.target,
                "protected delivery belongs to another client, network or target"
            );
        }
        let request: Value = serde_json::from_slice(&operation.bytes)?;
        if request["method"] == "delivery" && request["params"]["op"] == "prepare" {
            let prepare = decode_delivery_prepare(&request["params"])?;
            validate_new_delivery_prepare(&prepare)?;
        }
        let reconciliation = match &operation.reconciliation {
            Reconciliation::DeliveryBatch { kind, ids, binding } => {
                let (name, field) = match kind {
                    DeliveryBatchKind::Confirm => ("confirm_batch", "intent_ids"),
                    DeliveryBatchKind::Accept => ("accept_batch", "order_ids"),
                };
                ensure!(
                    request["method"] == "delivery"
                        && request["params"]["op"] == name
                        && request["params"][field] == json!(ids),
                    "stored batch request differs from its original IDs"
                );
                let mut rows = Vec::new();
                for id in ids {
                    let row = match kind {
                        DeliveryBatchKind::Confirm => self
                            .connection
                            .call("delivery", json!({"op":"find_intent","intent_id":id}))
                            .await?["order"]
                            .clone(),
                        DeliveryBatchKind::Accept => {
                            self.connection
                                .call("delivery", json!({"op":"get","order_id":id}))
                                .await?
                        }
                    };
                    ensure!(
                        row.is_object(),
                        "both original batch orders must be available before admission"
                    );
                    if matches!(kind, DeliveryBatchKind::Confirm) {
                        ensure!(
                            row["phase"] == "prepared",
                            "batch confirmation needs the original prepared orders"
                        );
                    } else {
                        ensure!(
                            !matches!(row["phase"].as_str(), Some("failed" | "refunded")),
                            "batch acceptance needs live receiver orders"
                        );
                    }
                    rows.push(row);
                }
                let rows: [Value; 2] = rows
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("batch requires two original orders"))?;
                let fresh = delivery_batch_binding(*kind, ids, &rows, &self.target)?;
                if let Some(original) = binding {
                    ensure!(
                        original == &fresh,
                        "original batch authorization changed before admission"
                    );
                }
                Reconciliation::DeliveryBatch {
                    kind: *kind,
                    ids: ids.clone(),
                    binding: Some(fresh),
                }
            }
            Reconciliation::DeliveryFlush {
                budget_id,
                batch_id,
                binding,
            } => {
                ensure!(
                    request["method"] == "delivery"
                        && request["params"]["op"] == "flush_budget"
                        && request["params"]["budget_id"] == *budget_id,
                    "stored flush request differs from its original budget"
                );
                let budgets = self
                    .connection
                    .call("delivery", json!({"op":"budgets"}))
                    .await?;
                let rows = budgets["budgets"]
                    .as_array()
                    .context("protected budget list missing")?;
                let mut selected = rows.iter().filter(|row| row["budget_id"] == *budget_id);
                let row = selected
                    .next()
                    .context("original flush budget is unavailable")?;
                ensure!(selected.next().is_none(), "protected budget is duplicated");
                let fresh = canonical_budget_batch(serde_json::from_value(row.clone())?)?;
                ensure!(
                    fresh.provider_peer == self.target
                        && delivery_flush_batch_id(&fresh)? == *batch_id,
                    "flush ready windows or fixed budget terms changed"
                );
                let status = self
                    .connection
                    .call("delivery", json!({"op":"status"}))
                    .await?;
                ensure!(
                    status["node_peer"] == self.target
                        && canonical_address(delivery_text(&status["wallet"], "address")?)?
                            == fresh.payee,
                    "flush must use the fixed provider Node and wallet"
                );
                if let Some(original) = binding {
                    ensure!(original == &fresh, "original flush authorization changed");
                }
                Reconciliation::DeliveryFlush {
                    budget_id: budget_id.clone(),
                    batch_id: batch_id.clone(),
                    binding: Some(fresh),
                }
            }
            _ => return Ok(operation),
        };
        self.require_active()?;
        let id = operation.snapshot.id;
        self.stored(move |db| db.bind_delivery(&id, reconciliation))
            .await
    }
    async fn reconcile_delivery_batch(&self, operation: Operation) -> Result<OperationSnapshot> {
        use crate::outbox::DeliveryBatchKind;
        let Reconciliation::DeliveryBatch { kind, ids, binding } = &operation.reconciliation else {
            anyhow::bail!("not a delivery batch");
        };
        let Some(binding) = binding else {
            return Ok(operation.snapshot);
        };
        let mut receipts = Vec::new();
        let mut all = true;
        for (id, expected) in ids.iter().zip(&binding.orders) {
            let order_id = delivery_text(expected, "order_id")?.to_owned();
            if matches!(kind, DeliveryBatchKind::Confirm) {
                let found = self
                    .connection
                    .call("delivery", json!({"op":"find_intent","intent_id":id}))
                    .await?;
                if found["order"].is_null() {
                    all = false;
                } else {
                    ensure!(
                        found["order"]["intent_id"] == *id
                            && delivery_authorization(&found["order"])? == *expected,
                        "batch intent lookup changed original order"
                    );
                }
            }
            let result = self
                .connection
                .call("delivery", json!({"op":"receipt","order_id":order_id}))
                .await?;
            let receipt = &result["receipt"];
            if receipt.is_null() || result["order"].is_null() {
                all = false;
                receipts.push(result);
                continue;
            }
            ensure!(
                receipt["network_id"] == operation.snapshot.network_id
                    && receipt["node_id"] == operation.snapshot.target_node
                    && receipt["order_id"] == expected["order_id"]
                    && receipt["intent_id"] == expected["intent_id"],
                "batch receipt belongs to another identity or member"
            );
            ensure!(
                delivery_authorization(&result["order"])? == *expected,
                "batch receipt changed protected budget or original terms"
            );
            let flag = match kind {
                DeliveryBatchKind::Confirm => "confirmed",
                DeliveryBatchKind::Accept => "accepted",
            };
            if receipt[flag] != true || receipt["authorized_by"] != operation.snapshot.client_id {
                all = false;
            }
            receipts.push(result);
        }
        let result = json!({"receipts":receipts,"all_authorized":all});
        let id = operation.snapshot.id;
        if all {
            self.stored(move |db| db.settle(&id, OperationState::Accepted, result))
                .await
        } else {
            self.stored(move |db| db.observe_unknown(&id, result)).await
        }
    }
}

fn validate_delivery_prepare(params: &Value, order: &Value) -> Result<()> {
    use base64::Engine;
    let prepare = decode_delivery_prepare(params)?;
    ensure!(
        valid_hash(&order["order_id"]),
        "prepared delivery order ID is missing or invalid"
    );
    for (field, requested) in [
        ("intent_id", &prepare.intent_id),
        ("receiver_peer", &prepare.receiver_peer),
        ("provider_peer", &prepare.provider_peer),
        ("name", &prepare.name),
    ] {
        ensure!(
            order[field].as_str() == Some(requested.as_str()),
            "delivery preparation changed {field}"
        );
    }
    ensure!(
        order["mode"] == serde_json::to_value(prepare.mode)?,
        "delivery preparation changed mode"
    );
    ensure!(
        order["acceptance"] == serde_json::to_value(prepare.acceptance)?,
        "delivery preparation changed acceptance"
    );
    ensure!(
        order["payment"]["budget_id"] == serde_json::to_value(prepare.budget_id)?,
        "delivery preparation changed protected budget"
    );
    let data = base64::engine::general_purpose::STANDARD.decode(&prepare.content_base64)?;
    ensure!(
        order["bytes"].as_u64() == Some(data.len() as u64)
            && order["sha256"] == hex::encode(Sha256::digest(&data)),
        "delivery content mismatch"
    );
    for (actual, maximum) in [
        ("total", &prepare.max_service_amount),
        ("gas_cap", &prepare.max_gas_amount),
    ] {
        let actual = order["payment"][actual]
            .as_str()
            .context("delivery amount missing")?;
        let actual = Amount::from_decimal_str(actual).context("invalid delivery amount")?;
        let maximum = Amount::from_decimal_str(maximum).context("invalid delivery maximum")?;
        ensure!(actual <= maximum, "delivery exceeds authorized budget");
    }
    Ok(())
}
fn input_lane(conversation_id: &str, target: &InputTarget) -> Result<String> {
    let target = match target {
        InputTarget::Task { task_id } | InputTarget::ChannelTask { task_id, .. } => {
            json!(["workspace_task", task_id])
        }
        other => serde_json::to_value(other)?,
    };
    Ok(format!("input:{conversation_id}:{target}"))
}

fn validate_memory_state(state: &Value, memory_id: &str) -> Result<()> {
    ensure!(
        state["memory_id"] == memory_id && (state["text"].is_string() || state["text"].is_null()),
        "memory state identity or text is invalid"
    );
    let metadata = &state["metadata"];
    ensure!(
        metadata["epoch"] == 1
            && valid_hash(&metadata["revision"])
            && valid_hash(&metadata["source_event_hash"])
            && metadata["control_revision"]
                .as_u64()
                .is_some_and(|v| v <= u32::MAX as u64),
        "invalid memory metadata"
    );
    ensure!(
        matches!(metadata["origin"].as_str(), Some("agent" | "user"))
            && metadata["user_controlled"].is_boolean()
            && metadata["essential"].is_boolean(),
        "invalid memory protection metadata"
    );
    Ok(())
}

#[cfg(test)]
mod offline_tests {
    use super::*;
    use crate::test_support::{receive, send, server};
    use vibeface_secure::{
        Identity,
        membership::{Genesis, Member, NetworkState},
    };

    #[tokio::test]
    async fn cancelled_read_storage_and_reconnect_release_the_lease_only_after_the_job_finishes()
    -> Result<()> {
        #[derive(Clone, Copy)]
        enum CacheRead {
            WriteState,
            Reconnect,
            Revoked,
        }
        for read in [
            CacheRead::WriteState,
            CacheRead::Reconnect,
            CacheRead::Revoked,
        ] {
            for poison in [false, true] {
                let dir = std::env::temp_dir()
                    .join(format!("native-read-storage-{}", uuid::Uuid::new_v4()));
                let mut key = ClientKey::create(&dir.join("key"), "fixture password")?;
                let node = Identity::generate()?;
                let state = NetworkState::new(Genesis::create(
                    &Identity::generate()?,
                    Member::client(&key.identity, "client", true)?,
                    Member::node(&node, "node")?,
                )?)?;
                let evidence = Arc::new(Mutex::new(Evidence {
                    counts: BTreeMap::new(),
                    inputs: BTreeMap::new(),
                    write_state: "writable".into(),
                    revoked: false,
                    controls: vec![],
                    settings: json!({"roots":[],"manager":null}),
                }));
                let (endpoint, server) = fixture(
                    &node.secret_hex(),
                    state.clone(),
                    key.device_id().into(),
                    evidence.clone(),
                    None,
                )
                .await?;
                let Endpoint::Gateway(entry) = &endpoint else {
                    unreachable!()
                };
                key.remember(&state.genesis.network_id, entry.clone())?;
                let client = Client::open(Arc::new(key), endpoint, dir.join("outbox")).await?;
                let network = client.network_id().to_owned();
                let client_id = client.client_id().to_owned();
                let target = client.target_node().to_owned();
                {
                    let mut observed = evidence.lock().expect("fixture");
                    observed.write_state = "read_only".into();
                    observed.revoked = matches!(read, CacheRead::Revoked);
                }
                let replacement = if !matches!(read, CacheRead::WriteState) {
                    Some(
                        fixture(&node.secret_hex(), state, client_id.clone(), evidence, None)
                            .await?,
                    )
                } else {
                    None
                };

                let outbox = client.outbox.clone();
                let weak_outbox = Arc::downgrade(&outbox);
                let (locked, lock_acquired) = tokio::sync::oneshot::channel();
                let (release, gate) = std::sync::mpsc::channel();
                let holder = tokio::task::spawn_blocking(move || -> Result<()> {
                    let store = outbox.lock().expect("fixture storage gate");
                    locked
                        .send(())
                        .map_err(|_| anyhow::anyhow!("fixture observer left"))?;
                    gate.recv().context("fixture storage gate closed")?;
                    assert!(!poison, "controlled outbox mutex poisoning");
                    drop(store);
                    drop(outbox);
                    Ok(())
                });
                lock_acquired.await?;
                let mut registered = client.generations.read_storage.subscribe();
                let reader = client.clone();
                let (read_task, replacement_server) = match replacement {
                    Some((endpoint, server)) => (
                        tokio::spawn(async move {
                            let connected = reader.reconnect(endpoint).await?;
                            connected.close();
                            Ok::<(), anyhow::Error>(())
                        }),
                        Some(server),
                    ),
                    None => (
                        tokio::spawn(async move {
                            reader.read(ReadRequest::WriteState).await.map(|_| ())
                        }),
                        None,
                    ),
                };
                loop {
                    let count = *registered.borrow_and_update();
                    if count != 0 {
                        assert_eq!(count, 1);
                        break;
                    }
                    registered.changed().await?;
                }
                read_task.abort();
                assert!(
                    read_task
                        .await
                        .expect_err("gated read was cancelled")
                        .is_cancelled()
                );
                let mut drained = Box::pin(client.wait_for_read_storage());
                assert!(
                    futures_util::poll!(drained.as_mut()).is_pending(),
                    "cancelling the read does not finish its blocking cache job"
                );
                release
                    .send(())
                    .map_err(|_| anyhow::anyhow!("fixture storage holder left"))?;
                if poison {
                    assert!(
                        holder
                            .await
                            .expect_err("fixture poisoned the mutex")
                            .is_panic()
                    );
                } else {
                    holder.await??;
                }
                drained.as_mut().await;
                drop(drained);
                assert_eq!(*registered.borrow(), 0);
                client.close();
                drop(client);
                // No scheduling delay between drain and these actual ownership/OS-lease checks.
                assert!(
                    weak_outbox.upgrade().is_none(),
                    "read job retained the retired outbox after drain"
                );
                let reopened = Outbox::open(&dir.join("outbox"), &network, &client_id)?;
                let proof = reopened.cached_profile(&target)?;
                assert_eq!(
                    proof.write_gate,
                    if poison || matches!(read, CacheRead::Revoked) {
                        WriteGate::Writable
                    } else {
                        WriteGate::Restricted
                    }
                );
                assert_eq!(proof.revoked, !poison && matches!(read, CacheRead::Revoked));
                drop(reopened);
                if let Some(server) = replacement_server {
                    server.await??;
                }
                server.await??;
                std::fs::remove_dir_all(dir)?;
            }
        }
        Ok(())
    }

    pub(super) struct Evidence {
        pub(super) counts: BTreeMap<String, u32>,
        pub(super) inputs: BTreeMap<String, Value>,
        pub(super) write_state: String,
        pub(super) revoked: bool,
        pub(super) controls: Vec<Value>,
        pub(super) settings: Value,
    }
    pub(super) async fn fixture(
        node_secret: &str,
        state: NetworkState,
        client_id: String,
        evidence: Arc<Mutex<Evidence>>,
        drop_message: Option<String>,
    ) -> Result<(Endpoint, tokio::task::JoinHandle<Result<()>>)> {
        let node = Identity::from_secret_hex(node_secret)?;
        let can_manage = state.project()?.client(&client_id)?.manage;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let entry = crate::Entry {
            origin: format!("http://{}", listener.local_addr()?),
            node_id: node.device_id(),
        };
        let task = tokio::spawn(async move {
            let (mut socket, mut channel) = server(&listener, &node).await?;
            loop {
                let request = match receive(&mut socket, &mut channel).await {
                    Ok(value) => value,
                    Err(_) => break,
                };
                let result = match request["method"].as_str() {
                    Some("authenticate") => {
                        if evidence.lock().expect("fixture evidence").revoked {
                            json!({"initialized":true,"principal":null,"revoked":true})
                        } else {
                            json!({"network_id":state.genesis.network_id,"principal":{"source":"membership","device_id":client_id,"can_manage":can_manage}})
                        }
                    }
                    Some("directory") => {
                        json!({"state":state,"now_ms":vibeface_protocol::now_ms()})
                    }
                    Some("subscribe") => {
                        json!({"subscribed":true,"vector":{},"replay":"none","notices":{"boot":"fixture","n":0}})
                    }
                    Some("write_state") => {
                        json!({"state":evidence.lock().expect("fixture evidence").write_state})
                    }
                    Some("configure_node") => {
                        let settings = {
                            let mut saved = evidence.lock().expect("fixture evidence");
                            *saved.counts.entry("configure_node".into()).or_default() += 1;
                            saved.settings = request["params"].clone();
                            saved.settings.clone()
                        };
                        if drop_message.as_deref() == Some("@configure_node") {
                            socket.close(None).await?;
                            break;
                        }
                        json!({"settings":settings})
                    }
                    Some("configure_provider") => {
                        {
                            let mut saved = evidence.lock().expect("fixture evidence");
                            *saved.counts.entry("configure_provider".into()).or_default() += 1;
                        }
                        if drop_message.as_deref() == Some("@configure_provider") {
                            socket.close(None).await?;
                            break;
                        }
                        json!({"settings":evidence.lock().expect("fixture evidence").settings})
                    }
                    Some("node_settings") => {
                        json!({"settings":evidence.lock().expect("fixture evidence").settings,"providers":[{"provider":"codex","env":{"SYNTHETIC_KEY":{"set":true}}}]})
                    }
                    Some(
                        method
                        @ ("local_access" | "test_webhook" | "confirm_writable" | "delivery"),
                    ) => {
                        let mut saved = evidence.lock().expect("fixture evidence");
                        *saved.counts.entry(method.into()).or_default() += 1;
                        json!({})
                    }
                    Some("rpc") => match request["params"]["method"].as_str() {
                        Some("cancel_manager") => {
                            let params = &request["params"];
                            evidence
                                .lock()
                                .expect("fixture evidence")
                                .controls
                                .push(params.clone());
                            json!({"cancel_requested":true,"job":{"conversation_id":params["conversation_id"],"trigger":params["trigger"],"state":{"state":"cancelled"}}})
                        }
                        Some("interrupt_work") => {
                            let params = &request["params"];
                            evidence
                                .lock()
                                .expect("fixture evidence")
                                .controls
                                .push(params.clone());
                            json!({"work_id":params["work_id"],"interrupt_requested":true,"confirmed":true})
                        }
                        Some("message") => {
                            let params = &request["params"];
                            let id = params["message_id"]
                                .as_str()
                                .context("message ID")?
                                .to_owned();
                            let mut body = params.clone();
                            let object = body.as_object_mut().context("input body")?;
                            let attestation = object.remove("attestation").context("signature")?;
                            object.remove("method");
                            object.remove("conversation_id");
                            object.insert("type".into(), json!("input_posted"));
                            vibeface_secure::verify(
                                &client_id,
                                vibeface_secure::join::ATTESTATION_DOMAIN,
                                &vibeface_secure::join::attestation_payload(
                                    &state.genesis.network_id,
                                    "chat",
                                    &body.to_string(),
                                )?,
                                attestation["signature"]
                                    .as_str()
                                    .context("signature bytes")?,
                            )?;
                            {
                                let mut saved = evidence.lock().expect("fixture evidence");
                                *saved.counts.entry(id.clone()).or_default() += 1;
                                saved.inputs.insert(id.clone(), params.clone());
                            }
                            if drop_message.as_deref() == Some(id.as_str()) {
                                socket.close(None).await?;
                                break;
                            }
                            json!({"accepted":true,"message_id":id})
                        }
                        Some("signed_receipt") => {
                            let query = &request["params"];
                            let id = query["body"]["message_id"]
                                .as_str()
                                .context("signed receipt ID")?;
                            let saved = evidence.lock().expect("fixture evidence");
                            let original =
                                saved.inputs.get(id).context("unrecorded signed input")?;
                            let mut body = original.clone();
                            let object = body.as_object_mut().context("recorded input")?;
                            object.remove("method");
                            object.remove("conversation_id");
                            object.remove("attestation");
                            object.insert("type".into(), json!("input_posted"));
                            let recorded = body == query["body"]
                                && original["attestation"] == query["attestation"];
                            json!({"network_id":state.genesis.network_id,"client_id":client_id,"scope_id":"chat","receipt":if recorded {"recorded"} else {"not_seen_here"},"event_hash":"a".repeat(64)})
                        }
                        Some("input_receipt") => {
                            let id = request["params"]["message_id"]
                                .as_str()
                                .context("receipt ID")?;
                            let saved = evidence.lock().expect("fixture evidence");
                            let input = saved
                                .inputs
                                .get(id)
                                .context("fixture has not accepted input")?;
                            json!({"message_id":id,"target":input["target"],"stage":"entry_accepted","retry_safe":false,"control_event":null,"actual_turn_id":null,"reason":null})
                        }
                        _ => anyhow::bail!("unexpected fixture RPC"),
                    },
                    _ => anyhow::bail!("unexpected fixture method"),
                };
                send(
                    &mut socket,
                    &mut channel,
                    json!({"id":request["id"],"result":result}),
                )
                .await?;
            }
            Ok(())
        });
        Ok((Endpoint::Gateway(entry), task))
    }
    struct GateSetup {
        dir: PathBuf,
        client: Client,
        evidence: Arc<Mutex<Evidence>>,
        node_secret: String,
        state: NetworkState,
        server: tokio::task::JoinHandle<Result<()>>,
    }
    impl GateSetup {
        async fn open() -> Result<Self> {
            Self::open_with_drop(None).await
        }
        async fn open_with_drop(drop_message: Option<String>) -> Result<Self> {
            let dir = std::env::temp_dir().join(format!("native-gate-{}", uuid::Uuid::new_v4()));
            let mut key = ClientKey::create(&dir.join("key"), "fixture password")?;
            let node = Identity::generate()?;
            let state = NetworkState::new(Genesis::create(
                &Identity::generate()?,
                Member::client(&key.identity, "client", true)?,
                Member::node(&node, "node")?,
            )?)?;
            let evidence = Arc::new(Mutex::new(Evidence {
                counts: BTreeMap::new(),
                inputs: BTreeMap::new(),
                write_state: "writable".into(),
                revoked: false,
                controls: vec![],
                settings: json!({"roots":[],"manager":null}),
            }));
            let (endpoint, server) = fixture(
                &node.secret_hex(),
                state.clone(),
                key.device_id().into(),
                evidence.clone(),
                drop_message,
            )
            .await?;
            let Endpoint::Gateway(entry) = &endpoint else {
                unreachable!()
            };
            key.remember(&state.genesis.network_id, entry.clone())?;
            let client = Client::open(Arc::new(key), endpoint, dir.join("outbox")).await?;
            Ok(Self {
                dir,
                client,
                evidence,
                node_secret: node.secret_hex(),
                state,
                server,
            })
        }
        async fn finish(self) -> Result<()> {
            self.client.close();
            self.client.wait_for_read_storage().await;
            drop(self.client);
            self.server.await??;
            std::fs::remove_dir_all(self.dir)?;
            Ok(())
        }
    }

    #[tokio::test]
    async fn malformed_refresh_revokes_write_admission_and_never_clears_a_fork() -> Result<()> {
        let setup = GateSetup::open().await?;
        assert!(setup.client.can_send_online());
        setup.evidence.lock().unwrap().write_state = "invalid".into();
        assert!(setup.client.read(ReadRequest::WriteState).await.is_err());
        assert!(!setup.client.can_send_online());
        assert_eq!(setup.client.write_gate.load(), WriteGate::Unknown);
        let target = setup.client.target.clone();
        assert_eq!(
            setup
                .client
                .stored(move |db| Ok(db.cached_profile(&target)?.write_gate))
                .await?,
            WriteGate::Unknown
        );
        for state in [
            "aligning",
            "read_only",
            "writable",
            "forked",
            "writable",
            "invalid",
        ] {
            setup.evidence.lock().unwrap().write_state = state.into();
            let response = setup.client.read(ReadRequest::WriteState).await;
            if state == "invalid" {
                assert!(response.is_err());
            } else {
                assert_eq!(response?["state"], state);
            }
            if state == "aligning" || state == "read_only" {
                assert_eq!(setup.client.write_gate.load(), WriteGate::Restricted);
            }
        }
        assert_eq!(setup.client.write_gate.load(), WriteGate::Forked);
        let target = setup.client.target.clone();
        assert_eq!(
            setup
                .client
                .stored(move |db| Ok(db.cached_profile(&target)?.write_gate))
                .await?,
            WriteGate::Forked
        );
        assert!(!setup.client.can_save_locally());
        assert!(!setup.client.can_send_online());
        setup.finish().await
    }

    #[tokio::test]
    async fn a_forked_reconnect_reconciles_an_unknown_input_without_replaying_its_bytes()
    -> Result<()> {
        let setup = GateSetup::open_with_drop(Some("fork-unknown".into())).await?;
        let sent = setup
            .client
            .submit(input(
                "fork-unknown",
                InputTarget::BotMain {
                    bot_id: "bot".into(),
                },
            ))
            .await?;
        assert_eq!(sent.state, OperationState::Unknown);
        let original = setup
            .client
            .stored(|db| Ok(db.get("fork-unknown")?.bytes))
            .await?;
        setup.evidence.lock().unwrap().write_state = "forked".into();
        let (endpoint, replacement_server) = fixture(
            &setup.node_secret,
            setup.state.clone(),
            setup.client.client_id().into(),
            setup.evidence.clone(),
            None,
        )
        .await?;
        let next = setup.client.reconnect(endpoint).await?;
        assert_eq!(next.write_gate.load(), WriteGate::Forked);
        assert_eq!(
            next.send_staged("fork-unknown").await?.state,
            OperationState::Unknown
        );
        assert_eq!(
            next.reconcile("fork-unknown").await?.state,
            OperationState::Accepted
        );
        assert_eq!(
            next.send_staged("fork-unknown").await?.state,
            OperationState::Accepted
        );
        assert_eq!(
            next.stored(|db| Ok(db.get("fork-unknown")?.bytes)).await?,
            original
        );
        assert_eq!(
            setup.evidence.lock().unwrap().counts.get("fork-unknown"),
            Some(&1)
        );
        next.close();
        drop(next);
        replacement_server.await??;
        setup.finish().await
    }

    #[tokio::test]
    async fn an_offline_generation_also_loses_stop_permission_when_a_late_fork_is_confirmed()
    -> Result<()> {
        let setup = GateSetup::open().await?;
        let old_observation = setup.client.write_gate.clone();
        let offline = setup
            .client
            .reopen_offline(setup.client.endpoint.clone())
            .await?;
        assert!(offline.can_write());
        // A response already read by the old online generation can finish after close.
        old_observation.confirm_fork();
        assert_eq!(
            offline.offline_block_reason(),
            Some(OfflineBlockReason::Forked)
        );
        assert!(!offline.can_write());
        assert!(!offline.can_save_locally());
        assert!(!offline.can_configure_node());
        assert!(
            offline
                .stage(Action::StopWork {
                    conversation_id: "chat".into(),
                    work_id: "late".into()
                })
                .await
                .is_err()
        );
        assert!(offline.pending().await?.is_empty());
        let target = offline.target.clone();
        let job = ReadStorageJob::register(
            offline.generations.read_storage.clone(),
            offline.outbox.clone(),
        );
        tokio::task::spawn_blocking(move || job.cache_write_gate(&target, &old_observation))
            .await??;
        let target = offline.target.clone();
        assert_eq!(
            offline
                .stored(move |db| Ok(db.cached_profile(&target)?.write_gate))
                .await?,
            WriteGate::Forked
        );
        let cached = offline.reopen_offline(offline.endpoint.clone()).await?;
        assert_eq!(offline.authority(), cached.authority());
        assert_eq!(offline.can_write(), cached.can_write());
        assert_eq!(offline.can_configure_node(), cached.can_configure_node());
        assert!(
            cached
                .stage(Action::StopWork {
                    conversation_id: "chat".into(),
                    work_id: "cached".into()
                })
                .await
                .is_err()
        );
        drop(cached);
        drop(offline);
        setup.finish().await
    }

    #[tokio::test]
    async fn an_old_writable_refresh_cannot_override_a_replacement_before_the_old_connection_closes()
    -> Result<()> {
        let setup = GateSetup::open().await?;
        let outbox = setup.client.outbox.clone();
        let (locked, acquired) = tokio::sync::oneshot::channel();
        let (release, released) = std::sync::mpsc::channel();
        let holder = tokio::task::spawn_blocking(move || {
            let _guard = outbox.lock().unwrap();
            locked.send(()).unwrap();
            released.recv().unwrap();
        });
        acquired.await?;
        let mut registered = setup.client.generations.read_storage.subscribe();
        setup.evidence.lock().unwrap().write_state = "read_only".into();
        let (endpoint, replacement_server) = fixture(
            &setup.node_secret,
            setup.state.clone(),
            setup.client.client_id().into(),
            setup.evidence.clone(),
            None,
        )
        .await?;
        let replacing = setup.client.clone();
        let reconnect = tokio::spawn(async move { replacing.reconnect(endpoint).await });
        while *registered.borrow_and_update() < 1 {
            registered.changed().await?;
        }
        assert!(
            setup.client.is_online(),
            "attach is waiting for cache before closing its predecessor"
        );
        assert_eq!(setup.client.write_gate.load(), WriteGate::Restricted);
        setup.evidence.lock().unwrap().write_state = "writable".into();
        let old = setup.client.clone();
        let stale = tokio::spawn(async move { old.read(ReadRequest::WriteState).await });
        while *registered.borrow_and_update() < 2 {
            registered.changed().await?;
        }
        assert!(
            setup.client.is_online(),
            "the stale response crosses the pre-close window"
        );
        assert_eq!(setup.client.write_gate.load(), WriteGate::Restricted);
        release.send(())?;
        holder.await?;
        assert_eq!(stale.await??["state"], "writable");
        let next = reconnect.await??;
        assert_eq!(next.write_gate.load(), WriteGate::Restricted);
        assert!(!next.can_send_online());
        let target = next.target.clone();
        assert_eq!(
            next.stored(move |db| Ok(db.cached_profile(&target)?.write_gate))
                .await?,
            WriteGate::Restricted
        );
        next.close();
        drop(next);
        replacement_server.await??;
        setup.finish().await
    }

    #[tokio::test]
    async fn queued_offline_stop_and_control_recheck_forked_authority_at_the_storage_boundary()
    -> Result<()> {
        for action in [
            Action::StopWork {
                conversation_id: "chat".into(),
                work_id: "queued-offline".into(),
            },
            Action::TestWebhook,
            Action::LocalAccess { enabled: true },
        ] {
            let setup = GateSetup::open().await?;
            let offline = setup
                .client
                .reopen_offline(setup.client.endpoint.clone())
                .await?;
            let outbox = offline.outbox.clone();
            let (locked, acquired) = tokio::sync::oneshot::channel();
            let (release, released) = std::sync::mpsc::channel();
            let holder = tokio::task::spawn_blocking(move || {
                let _guard = outbox.lock().unwrap();
                locked.send(()).unwrap();
                released.recv().unwrap();
            });
            acquired.await?;
            let mut staged = Box::pin(offline.stage(action.clone()));
            assert!(
                futures_util::poll!(staged.as_mut()).is_pending(),
                "entry admission passed before the storage queue"
            );
            setup.evidence.lock().unwrap().write_state = "forked".into();
            let (endpoint, replacement_server) = fixture(
                &setup.node_secret,
                setup.state.clone(),
                offline.client_id().into(),
                setup.evidence.clone(),
                None,
            )
            .await?;
            let mut registered = offline.generations.read_storage.subscribe();
            let connecting = offline.clone();
            let reconnect = tokio::spawn(async move { connecting.reconnect(endpoint).await });
            while *registered.borrow_and_update() < 1 {
                registered.changed().await?;
            }
            assert_eq!(
                offline.offline_block_reason(),
                Some(OfflineBlockReason::Forked)
            );
            release.send(())?;
            holder.await?;
            assert!(staged.await.is_err());
            assert!(
                offline.pending().await?.is_empty(),
                "no queued offline operation was inserted"
            );
            let online = reconnect.await??;
            assert!(
                online.can_write(),
                "online Forked membership keeps its safety/control permission"
            );
            assert_eq!(online.submit(action).await?.state, OperationState::Accepted);
            online.close();
            drop(online);
            drop(offline);
            replacement_server.await??;
            setup.finish().await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_refresh_jobs_and_a_b_a_reconnect_keep_memory_and_disk_forked() -> Result<()>
    {
        let setup = GateSetup::open().await?;
        let outbox = setup.client.outbox.clone();
        let (locked, acquired) = tokio::sync::oneshot::channel();
        let (release, released) = std::sync::mpsc::channel();
        let holder = tokio::task::spawn_blocking(move || {
            let _guard = outbox.lock().unwrap();
            locked.send(()).unwrap();
            released.recv().unwrap();
        });
        acquired.await?;
        let mut registered = setup.client.generations.read_storage.subscribe();
        let first = setup.client.clone();
        let stale = tokio::spawn(async move { first.read(ReadRequest::WriteState).await });
        while *registered.borrow_and_update() < 1 {
            registered.changed().await?;
        }
        setup.evidence.lock().unwrap().write_state = "forked".into();
        let second = setup.client.clone();
        let fork = tokio::spawn(async move { second.read(ReadRequest::WriteState).await });
        while *registered.borrow_and_update() < 2 {
            registered.changed().await?;
        }
        assert_eq!(setup.client.write_gate.load(), WriteGate::Forked);
        // Switch to another authenticated target while both A cache jobs wait.
        // B's writable observation must neither inherit nor clear A's confirmed fork.
        setup.evidence.lock().unwrap().write_state = "writable".into();
        let node_b = Identity::generate()?;
        let mut state = setup.state.clone();
        state.append(vibeface_secure::membership::GovernanceEvent::grant(
            &setup.client.key.identity,
            &state.project()?,
            Member::node(&node_b, "node B")?,
        )?)?;
        let (endpoint, replacement_server) = fixture(
            &node_b.secret_hex(),
            state.clone(),
            setup.client.client_id().into(),
            setup.evidence.clone(),
            None,
        )
        .await?;
        let third = setup.client.clone();
        let reconnect = tokio::spawn(async move { third.reconnect(endpoint).await });
        while *registered.borrow_and_update() < 3 {
            registered.changed().await?;
        }
        release.send(())?;
        holder.await?;
        assert_eq!(stale.await??["state"], "writable");
        assert_eq!(fork.await??["state"], "forked");
        let next = reconnect.await??;
        assert_ne!(next.generation(), setup.client.generation());
        assert!(!Arc::ptr_eq(&next.write_gate, &setup.client.write_gate));
        assert_eq!(next.write_gate.load(), WriteGate::Writable);
        assert!(next.can_send_online());
        let (endpoint_a, returning_server) = fixture(
            &setup.node_secret,
            state,
            next.client_id().into(),
            setup.evidence.clone(),
            None,
        )
        .await?;
        let returning = next.reconnect(endpoint_a).await?;
        assert!(Arc::ptr_eq(&returning.write_gate, &setup.client.write_gate));
        assert_eq!(returning.write_gate.load(), WriteGate::Forked);
        assert!(!returning.can_send_online());
        assert!(!returning.can_save_locally());
        let target = returning.target.clone();
        assert_eq!(
            returning
                .stored(move |db| Ok(db.cached_profile(&target)?.write_gate))
                .await?,
            WriteGate::Forked
        );
        let target_b = next.target.clone();
        assert_eq!(
            returning
                .stored(move |db| Ok(db.cached_profile(&target_b)?.write_gate))
                .await?,
            WriteGate::Writable
        );
        let offline = returning.reopen_offline(returning.endpoint.clone()).await?;
        assert_eq!(
            offline.offline_block_reason(),
            Some(OfflineBlockReason::Forked)
        );
        drop(offline);
        returning.close();
        drop(returning);
        drop(next);
        returning_server.await??;
        replacement_server.await??;
        setup.finish().await
    }

    pub(super) fn input(id: &str, target: InputTarget) -> Action {
        Action::Input {
            conversation_id: "chat".into(),
            input: InputRequest {
                message_id: id.into(),
                route: InputRoute {
                    target,
                    intent: InputIntent::Continue,
                    sequence: 0,
                    expected_revision: Some(1),
                },
                text: format!("input {id}"),
                attachments: vec![],
                report_results: true,
                quotes: None,
            },
        }
    }
    pub(super) fn provider_change() -> ProviderSettings {
        ProviderSettings {
            provider: Provider::Codex,
            bot: None,
            execution: None,
            execution_model: None,
            bin: None,
            app_server: None,
            opencode_endpoint: OpencodeEndpointChange::Keep,
            connect_local: false,
            env: BTreeMap::from([(
                "SYNTHETIC_KEY".into(),
                Some("synthetic-secret-never-in-review".into()),
            )]),
        }
    }
    #[tokio::test]
    async fn lost_settings_ack_uses_goal_readback_and_private_changes_require_explicit_group_review()
    -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("native-settings-review-{}", uuid::Uuid::new_v4()));
        let mut key = ClientKey::create(&dir.join("key"), "fixture password")?;
        let node = Identity::generate()?;
        let state = NetworkState::new(Genesis::create(
            &Identity::generate()?,
            Member::client(&key.identity, "client", true)?,
            Member::node(&node, "node")?,
        )?)?;
        let evidence = Arc::new(Mutex::new(Evidence {
            counts: BTreeMap::new(),
            inputs: BTreeMap::new(),
            write_state: "writable".into(),
            revoked: false,
            controls: vec![],
            settings: json!({"roots":[],"manager":null}),
        }));
        let (endpoint, first) = fixture(
            &node.secret_hex(),
            state.clone(),
            key.device_id().into(),
            evidence.clone(),
            Some("@configure_node".into()),
        )
        .await?;
        let Endpoint::Gateway(entry) = &endpoint else {
            unreachable!()
        };
        key.remember(&state.genesis.network_id, entry.clone())?;
        let key = Arc::new(key);
        let client = Client::open(key.clone(), endpoint, dir.join("outbox")).await?;
        let settings = NodeSettings {
            roots: vec![PathBuf::from("/controlled/project")],
            manager: None,
        };
        let request = client
            .submit(Action::NodeSettings(settings.clone()))
            .await?;
        assert_eq!(request.state, OperationState::Unknown);
        drop(client);
        first.await??;
        let (endpoint, second) = fixture(
            &node.secret_hex(),
            state.clone(),
            key.device_id().into(),
            evidence.clone(),
            None,
        )
        .await?;
        let client = Client::open(key.clone(), endpoint, dir.join("outbox")).await?;
        evidence.lock().expect("fixture").settings = json!({"roots":["/different"],"manager":null});
        assert_eq!(
            client.reconcile(&request.id).await?.state,
            OperationState::Unknown,
            "mismatched public state is not proof"
        );
        evidence.lock().expect("fixture").settings = serde_json::to_value(settings)?;
        assert_eq!(
            client.reconcile(&request.id).await?.state,
            OperationState::Accepted
        );
        assert_eq!(
            evidence
                .lock()
                .expect("fixture")
                .counts
                .get("configure_node"),
            Some(&1)
        );
        client.close();
        drop(client);
        second.await??;
        let (endpoint, third) = fixture(
            &node.secret_hex(),
            state.clone(),
            key.device_id().into(),
            evidence.clone(),
            Some("@configure_provider".into()),
        )
        .await?;
        let client = Client::open(key.clone(), endpoint, dir.join("outbox")).await?;
        let parent = client
            .submit(Action::ProviderSettings(provider_change()))
            .await?;
        assert_eq!(parent.state, OperationState::Unknown);
        drop(client);
        third.await??;
        let (endpoint, fourth) = fixture(
            &node.secret_hex(),
            state,
            key.device_id().into(),
            evidence.clone(),
            None,
        )
        .await?;
        let client = Client::open(key, endpoint, dir.join("outbox")).await?;
        assert_eq!(
            client.reconcile(&parent.id).await?.state,
            OperationState::Unknown,
            "a secret-set flag cannot prove which value was applied"
        );
        let task = client
            .stage_after(
                Action::Workspace {
                    command: WorkspaceCommand::CreateTask {
                        task_id: "later-task".into(),
                        channel_id: None,
                        parent_task_id: None,
                        owner_bot: "bot".into(),
                        title: "held".into(),
                        request: "must not run".into(),
                        expected_result: "none".into(),
                        source_events: vec![],
                        dependencies: vec![],
                        reply_only: false,
                        provider: None,
                        model: None,
                        cwd: None,
                    },
                },
                vec![parent.id.clone()],
            )
            .await?;
        let child = client
            .stage_after(
                input(
                    "dependent-input",
                    InputTarget::Task {
                        task_id: "later-task".into(),
                    },
                ),
                vec![task.id.clone()],
            )
            .await?;
        let same_lane = client
            .stage(Action::ProviderSettings(provider_change()))
            .await?;
        let review = client.review_settings(&parent.id).await?;
        assert!(review.has_secret_changes);
        assert!(!format!("{review:?}").contains("synthetic-secret-never-in-review"));
        assert_eq!(review.dependent_ids.len(), 3);
        let mut foreign = review.clone();
        foreign.target_node = "other-node".into();
        assert!(
            client
                .close_unknown_settings(foreign, "wrong target".into())
                .await
                .is_err()
        );
        let closed=client.close_unknown_settings(review,"Reviewed the original Node; do not resend this operation or its queued dependents.".into()).await?;
        assert_eq!(closed.len(), 4);
        assert!(
            closed
                .iter()
                .all(|snapshot| snapshot.state == OperationState::ClosedByUser)
        );
        let parent_id = parent.id.clone();
        assert_eq!(
            client
                .stored(move |db| db.settle(
                    &parent_id,
                    OperationState::Accepted,
                    json!({"late":true})
                ))
                .await?
                .state,
            OperationState::ClosedByUser
        );
        for id in [&task.id, &child.id, &same_lane.id] {
            assert_eq!(
                client.send_staged(id).await?.state,
                OperationState::ClosedByUser
            );
        }
        assert_eq!(
            evidence.lock().expect("fixture").counts,
            BTreeMap::from([
                ("configure_node".into(), 1),
                ("configure_provider".into(), 1)
            ])
        );
        client.close();
        drop(client);
        fourth.await??;
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
    #[tokio::test]
    async fn current_member_safety_stops_work_on_read_only_and_forked_nodes_without_starting_work()
    -> Result<()> {
        let dir = std::env::temp_dir().join(format!("native-stop-policy-{}", uuid::Uuid::new_v4()));
        let mut key = ClientKey::create(&dir.join("key"), "fixture password")?;
        let node = Identity::generate()?;
        let state = NetworkState::new(Genesis::create(
            &Identity::generate()?,
            Member::client(&key.identity, "client", true)?,
            Member::node(&node, "node")?,
        )?)?;
        let evidence = Arc::new(Mutex::new(Evidence {
            counts: BTreeMap::new(),
            inputs: BTreeMap::new(),
            write_state: "read_only".into(),
            revoked: false,
            controls: vec![],
            settings: json!({"roots":[],"manager":null}),
        }));
        let (endpoint, server) = fixture(
            &node.secret_hex(),
            state.clone(),
            key.device_id().into(),
            evidence.clone(),
            None,
        )
        .await?;
        let Endpoint::Gateway(entry) = &endpoint else {
            unreachable!()
        };
        key.remember(&state.genesis.network_id, entry.clone())?;
        let client = Client::open(Arc::new(key), endpoint, dir.join("outbox")).await?;
        assert!(client.can_control());
        assert!(!client.can_send_online());
        let staged = client
            .submit(input(
                "must-stay-local",
                InputTarget::BotMain {
                    bot_id: "bot".into(),
                },
            ))
            .await?;
        assert_eq!(staged.state, OperationState::Prepared);
        assert_eq!(
            client
                .submit(Action::StopReply {
                    conversation_id: "chat".into(),
                    trigger: "message:original".into()
                })
                .await?
                .state,
            OperationState::Accepted
        );
        evidence.lock().expect("fixture").write_state = "forked".into();
        client.read(ReadRequest::WriteState).await?;
        assert!(client.can_control());
        assert!(!client.can_save_locally());
        assert!(
            client
                .stage(input(
                    "must-not-stage",
                    InputTarget::BotMain {
                        bot_id: "bot".into()
                    }
                ))
                .await
                .is_err()
        );
        assert_eq!(
            client
                .submit(Action::StopWork {
                    conversation_id: "chat".into(),
                    work_id: "original-work".into()
                })
                .await?
                .state,
            OperationState::Accepted
        );
        assert_eq!(
            client.send_staged("must-stay-local").await?.state,
            OperationState::Prepared
        );
        {
            let saved = evidence.lock().expect("fixture");
            assert!(saved.counts.is_empty());
            assert_eq!(
                saved.controls,
                vec![
                    json!({"method":"cancel_manager","conversation_id":"chat","trigger":"message:original"}),
                    json!({"method":"interrupt_work","conversation_id":"chat","work_id":"original-work"})
                ]
            );
        }
        client.close();
        drop(client);
        server.await??;
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
    #[tokio::test]
    async fn offline_queue_restart_and_concurrent_flush_preserve_exact_inputs_without_duplicate_effects()
    -> Result<()> {
        let dir = std::env::temp_dir().join(format!("native-offline-{}", uuid::Uuid::new_v4()));
        let mut key = ClientKey::create(&dir.join("key"), "client fixture password")?;
        let node = Identity::generate()?;
        let state = NetworkState::new(Genesis::create(
            &Identity::generate()?,
            Member::client(&key.identity, "client", true)?,
            Member::node(&node, "node")?,
        )?)?;
        let evidence = Arc::new(Mutex::new(Evidence {
            counts: BTreeMap::new(),
            inputs: BTreeMap::new(),
            write_state: "writable".into(),
            revoked: false,
            controls: vec![],
            settings: json!({"roots":[],"manager":null}),
        }));
        let (entry, first) = fixture(
            &node.secret_hex(),
            state.clone(),
            key.device_id().into(),
            evidence.clone(),
            None,
        )
        .await?;
        let Endpoint::Gateway(gateway) = &entry else {
            unreachable!()
        };
        key.remember(&state.genesis.network_id, gateway.clone())?;
        let original_endpoint = entry.clone();
        let client = Client::open(Arc::new(key), entry, dir.join("outbox")).await?;
        let task = InputTarget::Task {
            task_id: "task".into(),
        };
        let channel_task = InputTarget::ChannelTask {
            channel_id: "channel".into(),
            task_id: "task".into(),
            bot_id: "bot".into(),
        };
        let a = client.stage(input("offline-a", task.clone())).await?;
        assert_eq!((a.state, a.sequence), (OperationState::Prepared, Some(1)));
        let original = client.stored(|db| Ok(db.get("offline-a")?.bytes)).await?;
        client.close();
        first.await??;
        assert!(client.can_save_locally());
        drop(client);
        // No server listens here. The new process verifies its signed cache and only touches private storage.
        let key = Arc::new(ClientKey::open(
            &dir.join("key"),
            "client fixture password",
        )?);
        let client = Client::open_or_offline(key, original_endpoint, dir.join("outbox")).await?;
        assert!(!client.is_online());
        assert!(client.can_save_locally());
        assert_eq!(
            client
                .pending()
                .await?
                .iter()
                .map(|pending| (pending.id.as_str(), pending.state))
                .collect::<Vec<_>>(),
            vec![("offline-a", OperationState::Prepared)]
        );
        assert_eq!(
            client.stored(|db| Ok(db.get("offline-a")?.bytes)).await?,
            original
        );
        let b = client.stage(input("offline-b", channel_task)).await?;
        let c = client.stage(input("offline-c", task.clone())).await?;
        assert_eq!(
            (b.sequence, c.sequence),
            (Some(2), Some(3)),
            "task and channel-task share one durable sequence"
        );
        assert_eq!(
            client.send_staged("offline-a").await?.state,
            OperationState::Prepared,
            "a closed transport never admits the write"
        );
        assert!(evidence.lock().expect("fixture").counts.is_empty());
        let (entry, second) = fixture(
            &node.secret_hex(),
            state.clone(),
            client.client_id().into(),
            evidence.clone(),
            Some("offline-a".into()),
        )
        .await?;
        let next = client.reconnect(entry).await?;
        drop(client);
        let (one, two) = tokio::join!(next.send_staged("offline-a"), next.send_staged("offline-a"));
        one?;
        two?;
        second.await??;
        assert_eq!(
            evidence.lock().expect("fixture").counts.get("offline-a"),
            Some(&1)
        );
        let d = next
            .stage_after(
                input(
                    "offline-d",
                    InputTarget::BotMain {
                        bot_id: "other".into(),
                    },
                ),
                vec!["offline-a".into()],
            )
            .await?;
        assert_eq!(d.state, OperationState::Prepared);
        let e = next.stage(input("offline-e", task)).await?;
        assert_eq!(
            (e.state, e.sequence),
            (OperationState::Prepared, Some(4)),
            "new input can be durably saved behind an unknown outcome"
        );
        drop(next);
        let key = Arc::new(ClientKey::open(
            &dir.join("key"),
            "client fixture password",
        )?);
        let (entry, third) = fixture(
            &node.secret_hex(),
            state,
            key.device_id().into(),
            evidence.clone(),
            None,
        )
        .await?;
        let client = Client::open(key, entry, dir.join("outbox")).await?;
        assert_eq!(
            client.stored(|db| Ok(db.get("offline-a")?.bytes)).await?,
            original
        );
        assert_eq!(
            client.send_staged("offline-b").await?.state,
            OperationState::Prepared,
            "unknown input blocks its lane"
        );
        assert_eq!(
            client.send_staged("offline-d").await?.state,
            OperationState::Prepared,
            "unknown prerequisite blocks another lane"
        );
        assert_eq!(evidence.lock().expect("fixture").counts.len(), 1);
        assert_eq!(
            client.reconcile("offline-a").await?.state,
            OperationState::Accepted
        );
        assert_eq!(
            client.send_staged("offline-c").await?.state,
            OperationState::Prepared,
            "earlier saved inputs preserve order"
        );
        let (one, two) = tokio::join!(
            client.send_staged("offline-b"),
            client.send_staged("offline-b")
        );
        one?;
        two?;
        assert_eq!(
            client.send_staged("offline-e").await?.state,
            OperationState::Prepared,
            "saved inputs cannot overtake an earlier sequence"
        );
        assert_eq!(
            client.send_staged("offline-c").await?.state,
            OperationState::Accepted
        );
        assert_eq!(
            client.send_staged("offline-e").await?.state,
            OperationState::Accepted
        );
        assert_eq!(
            client.send_staged("offline-d").await?.state,
            OperationState::Accepted
        );
        assert!(client.pending().await?.is_empty());
        assert_eq!(
            evidence.lock().expect("fixture").counts,
            BTreeMap::from([
                ("offline-a".into(), 1),
                ("offline-b".into(), 1),
                ("offline-c".into(), 1),
                ("offline-d".into(), 1),
                ("offline-e".into(), 1)
            ])
        );
        client.close();
        drop(client);
        third.await??;
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}

fn terminal_reply(state: &Value) -> bool {
    matches!(
        state.as_str(),
        Some("cancelled" | "interrupted" | "completed" | "failed" | "rejected")
    )
}

#[cfg(test)]
mod prepaid_tests {
    use super::*;
    use crate::test_support::{receive, send, server};
    use vibeface_secure::{
        Identity,
        membership::{Genesis, Member, NetworkState},
    };

    const PAYER: &str = "0x1111111111111111111111111111111111111111";
    const PAYEE: &str = "0x2222222222222222222222222222222222222222";
    const ASSET: &str = "0x3333333333333333333333333333333333333333";
    struct Evidence {
        orders: [Value; 2],
        prepared: Vec<Value>,
        budget: DeliveryBudgetBatch,
        receipts: [bool; 2],
        receipt_client: String,
        receipt_node: String,
        receipt_network: String,
        mutation_count: usize,
        packets: Vec<Value>,
        reads: Vec<String>,
        drop_ack: bool,
        prepare_reply: Option<Value>,
        find_intent_reply: Option<Value>,
        receipt_reply: Option<Value>,
        absent_first: bool,
        corrupt_budget: bool,
    }
    fn orders(target: &str, receiver: bool) -> [Value; 2] {
        [1u8, 2].map(|index| json!({
            "order_id":format!("{index:064x}"),"intent_id":format!("00000000-0000-4000-8000-{index:012x}"),
            "role":if receiver{"receiver"}else{"sender"},"mode":"paid","acceptance":"recoverable",
            "source_peer":if receiver{"a".repeat(64)}else{target.into()},"receiver_peer":if receiver{target.into()}else{"b".repeat(64)},"provider_peer":"c".repeat(64),
            "name":format!("fixture-{index}.bin"),"bytes":1,"sha256":hex::encode(Sha256::digest([index])),
            "phase":if receiver{"cipher_held"}else{"prepared"},"evidence":"none",
            "payment":{"state":"prepared","chain_id":"31337","asset":ASSET,"payer":PAYER,"provider_wallet":PAYEE,
                "delivery_fee":"1","reservation_fee":"1","priority_fee":"0","total":"2","gas_cap":"3","budget_id":"d".repeat(64)},
            "deadlines":{"quote_expires_at":10,"hold_deadline":20,"key_deadline":30,"open_deadline":40,"retain_until":50,"priority_deadline":25},
            "windows":[{"index":0,"bytes":1,"committed_bytes":69,"state":"pending","decryption_proven":false}]
        }))
    }
    fn prepared_order(node: &str, prepare: &DeliveryPrepare) -> Result<Value> {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD.decode(&prepare.content_base64)?;
        Ok(json!({
            "order_id": hex::encode(Sha256::digest(prepare.intent_id.as_bytes())),
            "intent_id": prepare.intent_id,
            "role": "sender",
            "mode": prepare.mode,
            "acceptance": prepare.acceptance,
            "source_peer": node,
            "receiver_peer": prepare.receiver_peer,
            "provider_peer": prepare.provider_peer,
            "name": prepare.name,
            "bytes": bytes.len(),
            "sha256": hex::encode(Sha256::digest(&bytes)),
            "phase": "prepared",
            "payment": match prepare.mode {
                DeliveryMode::Paid => json!({"state":"prepared","total":"2","gas_cap":"3","budget_id":prepare.budget_id}),
                DeliveryMode::Charity => json!({"state":"free","total":"0","gas_cap":"0","budget_id":null}),
            },
        }))
    }
    fn budget(target: &str, orders: &[Value; 2]) -> DeliveryBudgetBatch {
        DeliveryBudgetBatch {
            budget_id: "d".repeat(64),
            payer: PAYER.into(),
            payee: PAYEE.into(),
            provider_peer: target.into(),
            asset: ASSET.into(),
            ready_windows: orders
                .iter()
                .map(|order| DeliveryReadyWindow {
                    order_id: order["order_id"].as_str().unwrap().into(),
                    index: 0,
                })
                .collect(),
        }
    }
    async fn fixture(
        node_secret: &str,
        state: NetworkState,
        client_id: String,
        evidence: Arc<Mutex<Evidence>>,
    ) -> Result<(Endpoint, tokio::task::JoinHandle<Result<()>>)> {
        let node = Identity::from_secret_hex(node_secret)?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let entry = crate::Entry {
            origin: format!("http://{}", listener.local_addr()?),
            node_id: node.device_id(),
        };
        let task = tokio::spawn(async move {
            let (mut socket, mut channel) = server(&listener, &node).await?;
            loop {
                let request = match receive(&mut socket, &mut channel).await {
                    Ok(request) => request,
                    Err(_) => break,
                };
                let mut drop_ack = false;
                let result = match request["method"].as_str() {
                    Some("authenticate") => {
                        json!({"network_id":state.genesis.network_id,"principal":{"source":"membership","device_id":client_id,"can_manage":true}})
                    }
                    Some("directory") => {
                        json!({"state":state,"now_ms":vibeface_protocol::now_ms()})
                    }
                    Some("subscribe") => {
                        json!({"subscribed":true,"vector":{},"replay":"none","notices":{"boot":"fixture","n":0}})
                    }
                    Some("write_state") => json!({"state":"writable"}),
                    Some("delivery") => {
                        let params = &request["params"];
                        let op = params["op"].as_str().context("delivery op")?;
                        let mut saved = evidence.lock().unwrap();
                        saved.reads.push(op.into());
                        match op {
                            "budgets" => json!({"budgets":[saved.budget]}),
                            "status" => {
                                json!({"node_peer":node.device_id(),"wallet":{"state":"unlocked","address":PAYEE}})
                            }
                            "find_intent" => {
                                let order = saved
                                    .prepared
                                    .iter()
                                    .find(|order| order["intent_id"] == params["intent_id"])
                                    .or_else(|| {
                                        saved
                                            .orders
                                            .iter()
                                            .enumerate()
                                            .find(|(index, order)| {
                                                order["intent_id"] == params["intent_id"]
                                                    && !(saved.absent_first && *index == 0)
                                            })
                                            .map(|(_, order)| order)
                                    });
                                saved
                                    .find_intent_reply
                                    .clone()
                                    .unwrap_or_else(|| json!({"order":order}))
                            }
                            "get" => saved
                                .orders
                                .iter()
                                .find(|order| order["order_id"] == params["order_id"])
                                .context("original order")?
                                .clone(),
                            "receipt" => {
                                let (order, authorized) = saved
                                    .orders
                                    .iter()
                                    .zip(saved.receipts)
                                    .chain(saved.prepared.iter().map(|order| (order, false)))
                                    .find(|(order, _)| order["order_id"] == params["order_id"])
                                    .context("original receipt")?;
                                let mut order = order.clone();
                                if saved.corrupt_budget {
                                    order["payment"]["budget_id"] = json!("e".repeat(64));
                                }
                                saved.receipt_reply.clone().unwrap_or_else(|| {
                                    json!({"order":order,"receipt":{"network_id":saved.receipt_network,"node_id":saved.receipt_node,"order_id":order["order_id"],"intent_id":order["intent_id"],"authorized_by":saved.receipt_client,"confirmed":authorized,"accepted":authorized}})
                                })
                            }
                            "prepare" => {
                                let prepare = decode_delivery_prepare(params)?;
                                validate_new_delivery_prepare(&prepare)?;
                                let order = prepared_order(&node.device_id(), &prepare)?;
                                saved.mutation_count += 1;
                                saved.packets.push(request.clone());
                                saved.prepared.push(order.clone());
                                drop_ack = saved.drop_ack;
                                saved.drop_ack = false;
                                saved.prepare_reply.clone().unwrap_or(order)
                            }
                            "confirm_batch" | "accept_batch" | "flush_budget" => {
                                saved.mutation_count += 1;
                                saved.packets.push(request.clone());
                                drop_ack = saved.drop_ack;
                                saved.drop_ack = false;
                                if op == "flush_budget" {
                                    json!({"budget_id":saved.budget.budget_id,"queued":true})
                                } else {
                                    saved.receipts = [true, true];
                                    json!({"orders":saved.orders})
                                }
                            }
                            _ => {
                                anyhow::bail!("fixture refuses non-allowlisted delivery operation")
                            }
                        }
                    }
                    _ => anyhow::bail!("fixture refuses non-delivery business effects"),
                };
                if drop_ack {
                    socket.close(None).await?;
                    break;
                }
                send(
                    &mut socket,
                    &mut channel,
                    json!({"id":request["id"],"result":result}),
                )
                .await?;
            }
            Ok(())
        });
        Ok((Endpoint::Gateway(entry), task))
    }
    struct Setup {
        dir: PathBuf,
        node_secret: String,
        state: NetworkState,
        key: Arc<ClientKey>,
        client: Client,
        evidence: Arc<Mutex<Evidence>>,
        server: tokio::task::JoinHandle<Result<()>>,
    }
    async fn setup_prepaid(receiver: bool, flush: bool, drop_ack: bool) -> Result<Setup> {
        let dir =
            std::env::temp_dir().join(format!("vibeface-prepaid-client-{}", uuid::Uuid::new_v4()));
        let mut key = ClientKey::create(&dir.join("key"), "controlled prepaid fixture password")?;
        let node = Identity::generate()?;
        let state = NetworkState::new(Genesis::create(
            &Identity::generate()?,
            Member::client(&key.identity, "fixture", true)?,
            Member::node(&node, "fixture Node")?,
        )?)?;
        let mut rows = orders(&node.device_id(), receiver);
        if flush {
            for order in &mut rows {
                order["provider_peer"] = json!(node.device_id());
            }
        }
        let evidence = Arc::new(Mutex::new(Evidence {
            budget: budget(rows[0]["provider_peer"].as_str().unwrap(), &rows),
            orders: rows,
            prepared: vec![],
            receipts: [false, false],
            receipt_client: key.device_id().into(),
            receipt_node: node.device_id(),
            receipt_network: state.genesis.network_id.clone(),
            mutation_count: 0,
            packets: vec![],
            reads: vec![],
            drop_ack,
            prepare_reply: None,
            find_intent_reply: None,
            receipt_reply: None,
            absent_first: false,
            corrupt_budget: false,
        }));
        let (endpoint, server) = fixture(
            &node.secret_hex(),
            state.clone(),
            key.device_id().into(),
            evidence.clone(),
        )
        .await?;
        let Endpoint::Gateway(entry) = &endpoint else {
            unreachable!()
        };
        key.remember(&state.genesis.network_id, entry.clone())?;
        let key = Arc::new(key);
        let client = Client::open(key.clone(), endpoint, dir.join("outbox")).await?;
        Ok(Setup {
            dir,
            node_secret: node.secret_hex(),
            state,
            key,
            client,
            evidence,
            server,
        })
    }
    async fn reopen_prepaid(mut setup: Setup) -> Result<Setup> {
        setup.client.close();
        setup.server.await??;
        setup.client.wait_for_read_storage().await;
        drop(setup.client);
        let (endpoint, server) = fixture(
            &setup.node_secret,
            setup.state.clone(),
            setup.key.device_id().into(),
            setup.evidence.clone(),
        )
        .await?;
        setup.client = Client::open(setup.key.clone(), endpoint, setup.dir.join("outbox")).await?;
        setup.server = server;
        Ok(setup)
    }
    fn batch_action(receiver: bool, evidence: &Evidence) -> DeliveryAction {
        if receiver {
            DeliveryAction::AcceptBatch {
                order_ids: std::array::from_fn(|index| {
                    evidence.orders[index]["order_id"].as_str().unwrap().into()
                }),
            }
        } else {
            DeliveryAction::ConfirmBatch {
                intent_ids: std::array::from_fn(|index| {
                    evidence.orders[index]["intent_id"].as_str().unwrap().into()
                }),
            }
        }
    }
    #[test]
    fn prepaid_prepare_and_flush_bind_only_supported_terms() -> Result<()> {
        let rows = orders(&"a".repeat(64), false);
        let mut batch = budget(&"c".repeat(64), &rows);
        let original = delivery_flush_batch_id(&batch)?;
        batch.ready_windows.reverse();
        assert_eq!(delivery_flush_batch_id(&batch)?, original);
        batch.payer = "0x4444444444444444444444444444444444444444".into();
        assert_ne!(delivery_flush_batch_id(&batch)?, original);
        batch.ready_windows.push(batch.ready_windows[0].clone());
        assert!(delivery_flush_batch_id(&batch).is_err());
        let prepare = DeliveryPrepare {
            intent_id: uuid::Uuid::new_v4().to_string(),
            receiver_peer: "a".repeat(64),
            provider_peer: "b".repeat(64),
            mode: DeliveryMode::Paid,
            acceptance: DeliveryAcceptance::Strict,
            name: "fixture".into(),
            content_base64: "eA==".into(),
            max_service_amount: "2".into(),
            max_gas_amount: "3".into(),
            budget_id: Some("d".repeat(64)),
        };
        assert!(validate_new_delivery_prepare(&prepare).is_err());
        let mut prepare = prepare;
        prepare.acceptance = DeliveryAcceptance::Recoverable;
        prepare.budget_id = None;
        assert!(validate_new_delivery_prepare(&prepare).is_err());
        prepare.mode = DeliveryMode::Charity;
        assert!(validate_new_delivery_prepare(&prepare).is_ok());
        prepare.budget_id = Some("d".repeat(64));
        assert!(validate_new_delivery_prepare(&prepare).is_err());
        assert!(canonical_delivery_pair(["a".repeat(64), "a".repeat(64)], false).is_err());
        Ok(())
    }
    fn prepare_request() -> DeliveryPrepare {
        DeliveryPrepare {
            intent_id: "00000000-0000-4000-8000-000000000001".into(),
            receiver_peer: "b".repeat(64),
            provider_peer: "c".repeat(64),
            mode: DeliveryMode::Paid,
            acceptance: DeliveryAcceptance::Recoverable,
            name: "fixture-1.bin".into(),
            content_base64: "AQ==".into(),
            max_service_amount: "2".into(),
            max_gas_amount: "3".into(),
            budget_id: Some("d".repeat(64)),
        }
    }
    fn prepare_for_mode(mode: DeliveryMode) -> DeliveryPrepare {
        let mut prepare = prepare_request();
        prepare.mode = mode;
        if mode == DeliveryMode::Charity {
            prepare.max_service_amount = "0".into();
            prepare.max_gas_amount = "0".into();
            prepare.budget_id = None;
        }
        prepare
    }
    fn prepare_packet(prepare: &DeliveryPrepare) -> Value {
        json!({
            "id":format!("prepare-{}", prepare.intent_id),
            "method":"delivery",
            "params":{
                "op":"prepare",
                "intent_id":prepare.intent_id,
                "receiver_peer":prepare.receiver_peer,
                "provider_peer":prepare.provider_peer,
                "mode":prepare.mode,
                "acceptance":prepare.acceptance,
                "name":prepare.name,
                "content_base64":prepare.content_base64,
                "max_service_amount":prepare.max_service_amount,
                "max_gas_amount":prepare.max_gas_amount,
                "budget_id":prepare.budget_id,
            },
        })
    }
    #[test]
    fn prepare_and_authorization_reject_noncanonical_amounts_on_either_side() -> Result<()> {
        let request = prepare_packet(&prepare_request())["params"].clone();
        let order = orders(&"a".repeat(64), false)[0].clone();
        validate_delivery_prepare(&request, &order)?;
        let authorization = delivery_authorization(&order)?;
        assert_eq!(authorization["payment"]["total"], "2");
        assert_eq!(
            authorization["intent_id"],
            "00000000-0000-4000-8000-000000000001"
        );
        let mut changed = order.clone();
        changed["payment"]["total"] = json!("3");
        assert!(validate_delivery_prepare(&request, &changed).is_err());
        let mut larger_cap = request.clone();
        larger_cap["max_service_amount"] = json!("10");
        changed["payment"]["total"] = json!("9");
        validate_delivery_prepare(&larger_cap, &changed)?;
        for invalid in [
            "00".to_owned(),
            "01".into(),
            "115792089237316195423570985008687907853269984665640564039457584007913129639936".into(),
            "9".repeat(10_000),
        ] {
            for (actual, maximum) in [
                ("total", "max_service_amount"),
                ("gas_cap", "max_gas_amount"),
            ] {
                let mut changed = order.clone();
                changed["payment"][actual] = json!(invalid);
                assert!(validate_delivery_prepare(&request, &changed).is_err());
                let mut changed = request.clone();
                changed[maximum] = json!(invalid);
                assert!(validate_delivery_prepare(&changed, &order).is_err());
                let prepare = decode_delivery_prepare(&changed)?;
                assert!(validate_new_delivery_prepare(&prepare).is_err());
            }
            for field in [
                "delivery_fee",
                "reservation_fee",
                "priority_fee",
                "total",
                "gas_cap",
            ] {
                let mut changed = order.clone();
                changed["payment"][field] = json!(invalid);
                assert!(delivery_authorization(&changed).is_err());
            }
        }
        Ok(())
    }
    #[tokio::test]
    async fn prepare_submits_and_restores_original_intent_in_both_modes() -> Result<()> {
        for mode in [DeliveryMode::Paid, DeliveryMode::Charity] {
            let setup = setup_prepaid(false, false, false).await?;
            let prepare = prepare_for_mode(mode);
            let direct_packet = prepare_packet(&prepare);
            let direct_action = Action::Delivery(DeliveryAction::Prepare(prepare.clone()));
            let direct = setup.client.submit(direct_action.clone()).await?;
            assert_eq!(direct.state, OperationState::Accepted);
            assert_eq!(direct.id, direct_packet["id"].as_str().unwrap());

            let mut prepare = prepare;
            prepare.intent_id = "00000000-0000-4000-8000-000000000003".into();
            prepare.name = "restored.bin".into();
            prepare.content_base64 = "AgM=".into();
            let restored_packet = prepare_packet(&prepare);
            let restored_action = Action::Delivery(DeliveryAction::Prepare(prepare));
            let staged = setup.client.stage(restored_action.clone()).await?;
            assert_eq!(staged.id, restored_packet["id"].as_str().unwrap());
            assert_eq!(staged.state, OperationState::Prepared);
            assert_eq!(setup.evidence.lock().unwrap().mutation_count, 1);

            let setup = reopen_prepaid(setup).await?;
            let result = setup.client.send_staged(&staged.id).await?;
            assert_eq!(result.id, staged.id);
            assert_eq!(result.state, OperationState::Accepted);
            let lookup = staged.id.clone();
            let restored = setup.client.stored(move |db| db.get(&lookup)).await?;
            assert_eq!(restored.bytes, serde_json::to_vec(&restored_packet)?);
            for (original, action) in [(direct, direct_action), (result, restored_action)] {
                let resent = setup.client.send_staged(&original.id).await?;
                assert_eq!(resent.state, OperationState::Accepted);
                assert_eq!(resent.result, original.result);
                let submitted = setup.client.submit(action).await?;
                assert_eq!(submitted.id, original.id);
                assert_eq!(submitted.result, original.result);
            }
            {
                let evidence = setup.evidence.lock().unwrap();
                assert_eq!(evidence.mutation_count, 2);
                assert_eq!(
                    evidence.packets.as_slice(),
                    &[direct_packet, restored_packet]
                );
            }
            setup.client.close();
            setup.server.await??;
            drop(setup.client);
            std::fs::remove_dir_all(setup.dir)?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn invalid_direct_prepare_order_id_leaves_outcome_unknown_without_resend() -> Result<()> {
        for (mode, order_id) in [
            (DeliveryMode::Paid, None),
            (DeliveryMode::Charity, Some("AB".repeat(32))),
        ] {
            let setup = setup_prepaid(false, false, false).await?;
            let prepare = prepare_for_mode(mode);
            let original_packet = prepare_packet(&prepare);
            let mut reply = prepared_order(setup.client.target_node(), &prepare)?;
            if let Some(order_id) = order_id {
                reply["order_id"] = json!(order_id);
            } else {
                reply.as_object_mut().unwrap().remove("order_id");
            }
            setup.evidence.lock().unwrap().prepare_reply = Some(reply);
            let action = Action::Delivery(DeliveryAction::Prepare(prepare));
            let error = setup
                .client
                .submit(action.clone())
                .await
                .err()
                .context("invalid direct prepare response was accepted")?;
            assert_eq!(
                error.to_string(),
                "prepared delivery order ID is missing or invalid"
            );
            let id = original_packet["id"].as_str().unwrap();
            assert_eq!(
                setup.client.submit(action).await?.state,
                OperationState::Unknown
            );
            assert_eq!(
                setup.client.send_staged(id).await?.state,
                OperationState::Unknown
            );
            let lookup = id.to_owned();
            let restored = setup.client.stored(move |db| db.get(&lookup)).await?;
            assert_eq!(restored.snapshot.state, OperationState::Unknown);
            assert_eq!(restored.snapshot.id, id);
            assert_eq!(restored.bytes, serde_json::to_vec(&original_packet)?);
            {
                let evidence = setup.evidence.lock().unwrap();
                assert_eq!(evidence.mutation_count, 1);
                assert_eq!(evidence.packets.as_slice(), &[original_packet]);
            }
            setup.client.close();
            setup.server.await??;
            drop(setup.client);
            std::fs::remove_dir_all(setup.dir)?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn lost_prepare_ack_reconciles_original_request_in_both_modes_without_resend()
    -> Result<()> {
        for mode in [DeliveryMode::Paid, DeliveryMode::Charity] {
            let setup = setup_prepaid(false, false, true).await?;
            let prepare = prepare_for_mode(mode);
            let original_packet = prepare_packet(&prepare);
            let unknown = setup
                .client
                .submit(Action::Delivery(DeliveryAction::Prepare(prepare)))
                .await?;
            assert_eq!(unknown.state, OperationState::Unknown);
            let setup = reopen_prepaid(setup).await?;
            assert_eq!(
                setup.client.send_staged(&unknown.id).await?.state,
                OperationState::Unknown
            );
            let (original_order, original_receipt) = {
                let evidence = setup.evidence.lock().unwrap();
                let order = evidence.prepared[0].clone();
                let receipt = json!({
                    "order":order,
                    "receipt":{
                        "network_id":evidence.receipt_network,
                        "node_id":evidence.receipt_node,
                        "order_id":order["order_id"],
                        "intent_id":order["intent_id"],
                        "authorized_by":evidence.receipt_client,
                        "confirmed":false,
                        "accepted":false,
                    },
                });
                (order, receipt)
            };
            let mut wrong_intent = original_order.clone();
            wrong_intent["intent_id"] = json!("00000000-0000-4000-8000-000000000009");
            let mut invalid_lookup_id = original_order.clone();
            invalid_lookup_id["order_id"] = json!("not-an-order-id");
            let mut missing_lookup_id = original_order.clone();
            missing_lookup_id
                .as_object_mut()
                .unwrap()
                .remove("order_id");
            for (order, diagnostic) in [
                (Value::Null, None),
                (wrong_intent, Some("delivery intent lookup mismatch")),
                (
                    invalid_lookup_id,
                    Some("delivery intent lookup order ID is missing or invalid"),
                ),
                (
                    missing_lookup_id,
                    Some("delivery intent lookup order ID is missing or invalid"),
                ),
            ] {
                {
                    let mut evidence = setup.evidence.lock().unwrap();
                    evidence.find_intent_reply = Some(json!({"order":order}));
                    evidence.reads.clear();
                }
                let result = setup.client.reconcile(&unknown.id).await;
                if let Some(diagnostic) = diagnostic {
                    assert_eq!(
                        result
                            .err()
                            .context("incorrect intent lookup was accepted")?
                            .to_string(),
                        diagnostic
                    );
                } else {
                    assert_eq!(result?.state, OperationState::Unknown);
                }
                assert_eq!(setup.evidence.lock().unwrap().reads, ["find_intent"]);
            }
            setup.evidence.lock().unwrap().find_intent_reply = None;
            for (field, diagnostic) in [
                ("receipt", "delivery prepare receipt order ID mismatch"),
                ("order", "delivery prepare readback order ID mismatch"),
            ] {
                for order_id in [Some("ef".repeat(32)), None] {
                    let mut reply = original_receipt.clone();
                    if let Some(order_id) = order_id {
                        reply[field]["order_id"] = json!(order_id);
                    } else {
                        reply[field].as_object_mut().unwrap().remove("order_id");
                    }
                    setup.evidence.lock().unwrap().receipt_reply = Some(reply);
                    let result = setup.client.reconcile(&unknown.id).await;
                    assert_eq!(
                        result
                            .err()
                            .context("incorrect receipt order was accepted")?
                            .to_string(),
                        diagnostic
                    );
                }
            }
            setup.evidence.lock().unwrap().receipt_reply =
                Some(json!({"order":null,"receipt":null}));
            assert_eq!(
                setup.client.reconcile(&unknown.id).await?.state,
                OperationState::Unknown
            );
            let lookup = unknown.id.clone();
            let still_unknown = setup.client.stored(move |db| db.get(&lookup)).await?;
            assert_eq!(still_unknown.snapshot.state, OperationState::Unknown);
            assert_eq!(still_unknown.snapshot.id, unknown.id);
            assert_eq!(still_unknown.bytes, serde_json::to_vec(&original_packet)?);
            assert_eq!(
                setup.client.send_staged(&unknown.id).await?.state,
                OperationState::Unknown
            );
            {
                let mut evidence = setup.evidence.lock().unwrap();
                assert_eq!(evidence.mutation_count, 1);
                evidence.receipt_reply = None;
                evidence.reads.clear();
            }
            let result = setup.client.reconcile(&unknown.id).await?;
            assert_eq!(result.id, unknown.id);
            assert_eq!(result.state, OperationState::Accepted);
            assert_eq!(result.result, Some(original_receipt));
            let lookup = unknown.id.clone();
            let restored = setup.client.stored(move |db| db.get(&lookup)).await?;
            assert_eq!(restored.bytes, serde_json::to_vec(&original_packet)?);
            {
                let evidence = setup.evidence.lock().unwrap();
                assert_eq!(evidence.mutation_count, 1);
                assert_eq!(evidence.packets.as_slice(), &[original_packet]);
                assert_eq!(evidence.reads, ["find_intent", "receipt"]);
            }
            setup.client.close();
            setup.server.await??;
            drop(setup.client);
            std::fs::remove_dir_all(setup.dir)?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn malformed_new_and_restored_prepares_never_reach_write_admission() -> Result<()> {
        for (mode, field, diagnostic) in [
            (
                DeliveryMode::Paid,
                "max_service_amount",
                "invalid delivery service cap",
            ),
            (
                DeliveryMode::Charity,
                "max_gas_amount",
                "invalid delivery gas cap",
            ),
            (
                DeliveryMode::Paid,
                "unexpected",
                "invalid delivery prepare request",
            ),
        ] {
            let setup = setup_prepaid(false, false, false).await?;
            let prepare = prepare_for_mode(mode);
            let mut request = prepare_packet(&prepare);
            request["params"][field] = json!("00");
            if field != "unexpected" {
                let malformed = decode_delivery_prepare(&request["params"])?;
                let error = setup
                    .client
                    .stage(Action::Delivery(DeliveryAction::Prepare(malformed)))
                    .await
                    .err()
                    .context("new invalid delivery was staged")?;
                assert_eq!(error.to_string(), diagnostic);
            }
            assert!(setup.client.pending().await?.is_empty());

            // Install a durable row that bypassed the current SDK's typed staging guard.
            let mut operation = setup
                .client
                .prepare(Action::Delivery(DeliveryAction::Prepare(prepare)))?;
            operation.bytes = serde_json::to_vec(&request)?;
            let original_bytes = operation.bytes.clone();
            let staged = setup
                .client
                .stored(move |db| db.prepare(&operation))
                .await?;
            assert_eq!(staged.state, OperationState::Prepared);
            assert_eq!(staged.id, request["id"].as_str().unwrap());

            let setup = reopen_prepaid(setup).await?;
            let error = setup
                .client
                .send_staged(&staged.id)
                .await
                .err()
                .context("restored invalid delivery reached write admission")?;
            assert_eq!(error.to_string(), diagnostic);
            if field == "unexpected" {
                assert!(format!("{error:#}").contains("unknown field `unexpected`"));
            }
            let lookup = staged.id.clone();
            let restored = setup.client.stored(move |db| db.get(&lookup)).await?;
            assert_eq!(restored.snapshot.id, staged.id);
            assert_eq!(restored.snapshot.state, OperationState::Prepared);
            assert_eq!(restored.bytes, original_bytes);
            {
                let evidence = setup.evidence.lock().unwrap();
                assert_eq!(evidence.mutation_count, 0);
                assert!(evidence.packets.is_empty());
                assert!(!evidence.reads.iter().any(|op| op == "prepare"));
            }
            setup.client.close();
            setup.server.await??;
            drop(setup.client);
            std::fs::remove_dir_all(setup.dir)?;
        }
        Ok(())
    }
    #[tokio::test]
    async fn protected_delivery_producers_use_typed_local_ids_without_changing_core_wire()
    -> Result<()> {
        let setup = setup_prepaid(false, true, false).await?;
        let (intents, orders, budget): ([String; 2], [String; 2], DeliveryBudgetBatch) = {
            let evidence = setup.evidence.lock().unwrap();
            (
                std::array::from_fn(|index| {
                    evidence.orders[index]["intent_id"]
                        .as_str()
                        .unwrap()
                        .to_owned()
                }),
                std::array::from_fn(|index| {
                    evidence.orders[index]["order_id"]
                        .as_str()
                        .unwrap()
                        .to_owned()
                }),
                evidence.budget.clone(),
            )
        };
        let actions = [
            (
                DeliveryAction::ConfirmBatch {
                    intent_ids: [intents[1].clone(), intents[0].clone()],
                },
                json!({"op":"confirm_batch","intent_ids":intents}),
            ),
            (
                DeliveryAction::AcceptBatch {
                    order_ids: [orders[1].clone(), orders[0].clone()],
                },
                json!({"op":"accept_batch","order_ids":orders}),
            ),
            (
                DeliveryAction::FlushBudget(DeliveryFlushIntent {
                    budget_id: budget.budget_id.clone(),
                    batch_id: delivery_flush_batch_id(&budget)?,
                }),
                json!({"op":"flush_budget","budget_id":budget.budget_id}),
            ),
        ];
        let mut ids = std::collections::BTreeSet::new();
        for (action, expected_params) in actions {
            // Exercise the real producer and secure canonicalizer, not a hand-built request.
            let original = setup.client.prepare(Action::Delivery(action.clone()))?;
            let mut duplicate = action;
            match &mut duplicate {
                DeliveryAction::ConfirmBatch { intent_ids } => intent_ids.reverse(),
                DeliveryAction::AcceptBatch { order_ids } => order_ids.reverse(),
                DeliveryAction::FlushBudget(_) => {}
                _ => unreachable!(),
            }
            let repeated = setup.client.prepare(Action::Delivery(duplicate))?;
            assert_eq!(original.snapshot.id, repeated.snapshot.id);
            assert_eq!(original.bytes, repeated.bytes);
            assert!(
                ids.insert(original.snapshot.id.clone()),
                "different operations need distinct stable identities"
            );
            let wire: Value = serde_json::from_slice(&original.bytes)?;
            assert_eq!(
                wire,
                json!({"id":original.snapshot.id,"method":"delivery","params":expected_params})
            );
            vibeface_secure::membership::validate_hash(&original.snapshot.id)?;
            assert!(
                wire["params"].get("type").is_none(),
                "the local ID domain must not become a Core event body"
            );
            assert!(
                wire["params"].get("attestation").is_none(),
                "delivery uses the existing authenticated management contract"
            );
            assert_eq!(original.snapshot.network_id, setup.client.network_id());
            assert_eq!(original.snapshot.client_id, setup.client.client_id());
            assert_eq!(original.snapshot.target_node, setup.client.target_node());
            assert_eq!(original.snapshot.state, OperationState::Prepared);
        }
        assert_eq!(setup.evidence.lock().unwrap().mutation_count, 0);
        setup.client.close();
        setup.server.abort();
        drop(setup.client);
        drop(setup.key);
        std::fs::remove_dir_all(setup.dir)?;
        Ok(())
    }
    #[tokio::test]
    async fn lost_prepaid_batch_ack_reconciles_both_original_members_without_resend() -> Result<()>
    {
        for receiver in [false, true] {
            let Setup {
                dir,
                node_secret,
                state,
                key,
                client,
                evidence,
                server,
            } = setup_prepaid(receiver, false, true).await?;
            let action = batch_action(receiver, &evidence.lock().unwrap());
            let operation = client.submit(Action::Delivery(action.clone())).await?;
            assert_eq!(operation.state, OperationState::Unknown);
            let id = operation.id.clone();
            let lookup = id.clone();
            let original = client.stored(move |db| db.get(&lookup)).await?;
            let bytes = original.bytes.clone();
            let financial_binding = serde_json::to_value(&original.reconciliation)?;
            assert!(matches!(
                original.reconciliation,
                Reconciliation::DeliveryBatch {
                    binding: Some(_),
                    ..
                }
            ));
            server.await??;
            client.close();
            client.wait_for_read_storage().await;
            drop(client);
            // Reopen the actual durable outbox, rather than relying on in-memory bindings.
            let (endpoint, server) = fixture(
                &node_secret,
                state.clone(),
                key.device_id().into(),
                evidence.clone(),
            )
            .await?;
            let client = Client::open(key.clone(), endpoint, dir.join("outbox")).await?;
            {
                let mut evidence = evidence.lock().unwrap();
                evidence.receipts = [true, false];
                evidence.reads.clear();
            }
            assert_eq!(client.reconcile(&id).await?.state, OperationState::Unknown);
            assert_eq!(
                evidence
                    .lock()
                    .unwrap()
                    .reads
                    .iter()
                    .filter(|op| op.as_str() == "receipt")
                    .count(),
                2
            );
            if !receiver {
                evidence.lock().unwrap().absent_first = true;
                assert_eq!(client.reconcile(&id).await?.state, OperationState::Unknown);
                evidence.lock().unwrap().absent_first = false;
            }
            {
                let mut evidence = evidence.lock().unwrap();
                evidence.receipts = [true, true];
                evidence.receipt_client = "e".repeat(64);
            }
            assert_eq!(client.reconcile(&id).await?.state, OperationState::Unknown);
            evidence.lock().unwrap().receipt_client = key.device_id().into();
            evidence.lock().unwrap().corrupt_budget = true;
            assert!(client.reconcile(&id).await.is_err());
            evidence.lock().unwrap().corrupt_budget = false;
            evidence.lock().unwrap().receipt_node = "f".repeat(64);
            assert!(client.reconcile(&id).await.is_err());
            evidence.lock().unwrap().receipt_node = client.target_node().into();
            evidence.lock().unwrap().receipt_network = "f".repeat(64);
            assert!(client.reconcile(&id).await.is_err());
            evidence.lock().unwrap().receipt_network = state.genesis.network_id.clone();
            let mut reversed = action;
            match &mut reversed {
                DeliveryAction::ConfirmBatch { intent_ids } => intent_ids.reverse(),
                DeliveryAction::AcceptBatch { order_ids } => order_ids.reverse(),
                _ => unreachable!(),
            }
            let before = client
                .pending()
                .await?
                .into_iter()
                .find(|operation| operation.id == id)
                .context("durable unknown batch")?;
            let staged = client
                .stage_after(Action::Delivery(reversed.clone()), vec![])
                .await?;
            assert_eq!(staged.id, id);
            assert_eq!(staged.state, OperationState::Unknown);
            assert_eq!(staged.result, before.result);
            let repeated = client.submit(Action::Delivery(reversed.clone())).await?;
            assert_eq!(repeated.id, id);
            assert_eq!(repeated.state, OperationState::Unknown);
            assert_eq!(evidence.lock().unwrap().mutation_count, 1);
            let accepted = client.reconcile(&id).await?;
            assert_eq!(accepted.state, OperationState::Accepted);
            let staged = client
                .stage_after(Action::Delivery(reversed), vec![])
                .await?;
            assert_eq!(staged.id, id);
            assert_eq!(staged.state, OperationState::Accepted);
            assert_eq!(staged.result, accepted.result);
            let lookup = id.clone();
            assert_eq!(
                client.stored(move |db| Ok(db.get(&lookup)?.bytes)).await?,
                bytes
            );
            let lookup = id.clone();
            assert_eq!(
                client
                    .stored(move |db| Ok(serde_json::to_value(db.get(&lookup)?.reconciliation)?))
                    .await?,
                financial_binding
            );
            client.close();
            drop(client);
            drop(key);
            server.abort();
            std::fs::remove_dir_all(dir)?;
        }
        Ok(())
    }
    #[tokio::test]
    async fn live_prepaid_batch_ack_preserves_both_original_ids_and_terms() -> Result<()> {
        for receiver in [false, true] {
            let setup = setup_prepaid(receiver, false, false).await?;
            let action = batch_action(receiver, &setup.evidence.lock().unwrap());
            let operation = setup
                .client
                .submit(Action::Delivery(action.clone()))
                .await?;
            assert_eq!(operation.state, OperationState::Accepted);
            let staged = setup
                .client
                .stage_after(Action::Delivery(action), vec![])
                .await?;
            assert_eq!(staged.state, OperationState::Accepted);
            assert_eq!(staged.result, operation.result);
            let evidence = setup.evidence.lock().unwrap();
            assert_eq!(evidence.mutation_count, 1);
            let ids = if receiver {
                &evidence.packets[0]["params"]["order_ids"]
            } else {
                &evidence.packets[0]["params"]["intent_ids"]
            };
            let field = if receiver { "order_id" } else { "intent_id" };
            assert_eq!(
                ids,
                &json!([evidence.orders[0][field], evidence.orders[1][field]])
            );
            drop(evidence);
            setup.client.close();
            setup.server.abort();
            drop(setup.client);
            drop(setup.key);
            std::fs::remove_dir_all(setup.dir)?;
        }
        Ok(())
    }
    #[tokio::test]
    async fn flush_admission_and_lost_ack_are_distinct_and_stable() -> Result<()> {
        for drop_ack in [false, true] {
            let setup = setup_prepaid(false, true, drop_ack).await?;
            let batch = setup.evidence.lock().unwrap().budget.clone();
            let batch_id = delivery_flush_batch_id(&batch)?;
            let action = DeliveryAction::FlushBudget(DeliveryFlushIntent {
                budget_id: batch.budget_id.clone(),
                batch_id: batch_id.clone(),
            });
            let result = setup
                .client
                .submit(Action::Delivery(action.clone()))
                .await?;
            assert_eq!(
                result.state,
                if drop_ack {
                    OperationState::Unknown
                } else {
                    OperationState::Accepted
                }
            );
            let staged = setup
                .client
                .stage_after(Action::Delivery(action.clone()), vec![])
                .await?;
            assert_eq!(staged.state, result.state);
            assert_eq!(staged.result, result.result);
            if drop_ack {
                setup.server.await??;
                let (endpoint, server) = fixture(
                    &setup.node_secret,
                    setup.state.clone(),
                    setup.key.device_id().into(),
                    setup.evidence.clone(),
                )
                .await?;
                let client = setup.client.reconnect(endpoint).await?;
                setup.evidence.lock().unwrap().budget.ready_windows.clear();
                assert!(
                    client
                        .read(ReadRequest::Delivery(DeliveryRead::Budgets))
                        .await?["budgets"][0]["ready_windows"]
                        .as_array()
                        .unwrap()
                        .is_empty()
                );
                assert_eq!(
                    client.reconcile(&result.id).await?.state,
                    OperationState::Unknown,
                    "changed budget readback is not a lost flush admission receipt"
                );
                assert_eq!(client.submit(Action::Delivery(action)).await?.id, result.id);
                let mut later = batch.clone();
                later.ready_windows.remove(0);
                let pending = client
                    .submit(Action::Delivery(DeliveryAction::FlushBudget(
                        DeliveryFlushIntent {
                            budget_id: later.budget_id.clone(),
                            batch_id: delivery_flush_batch_id(&later)?,
                        },
                    )))
                    .await?;
                assert_eq!(
                    pending.state,
                    OperationState::Prepared,
                    "unknown original flush blocks a later batch"
                );
                assert_eq!(setup.evidence.lock().unwrap().mutation_count, 1);
                client.close();
                drop(client);
                server.abort();
            } else {
                setup.client.close();
                setup.server.abort();
            }
            drop(setup.client);
            drop(setup.key);
            std::fs::remove_dir_all(setup.dir)?;
        }
        Ok(())
    }
    #[tokio::test]
    async fn duplicate_protected_staging_rejects_added_removed_and_replaced_unknown_prerequisites()
    -> Result<()> {
        for flush in [false, true] {
            for initially_dependent in [false, true] {
                let setup = setup_prepaid(false, flush, false).await?;
                let first = setup.client.stage(Action::TestWebhook).await?;
                let second = setup.client.stage(Action::ConfirmWritable).await?;
                for id in [first.id.clone(), second.id.clone()] {
                    assert_eq!(
                        setup
                            .client
                            .stored(move |db| Ok(db.begin(&id)?.snapshot))
                            .await?
                            .state,
                        OperationState::Unknown
                    );
                }
                let action = if flush {
                    let batch = setup.evidence.lock().unwrap().budget.clone();
                    DeliveryAction::FlushBudget(DeliveryFlushIntent {
                        budget_id: batch.budget_id.clone(),
                        batch_id: delivery_flush_batch_id(&batch)?,
                    })
                } else {
                    batch_action(false, &setup.evidence.lock().unwrap())
                };
                let original_prerequisites = if initially_dependent {
                    vec![first.id.clone()]
                } else {
                    vec![]
                };
                let original = setup
                    .client
                    .stage_after(
                        Action::Delivery(action.clone()),
                        original_prerequisites.clone(),
                    )
                    .await?;
                let lookup = original.id.clone();
                let payload = setup
                    .client
                    .stored(move |db| Ok(serde_json::to_vec(&db.get(&lookup)?)?))
                    .await?;
                let changed = if initially_dependent {
                    vec![]
                } else {
                    vec![first.id.clone()]
                };
                assert!(
                    setup
                        .client
                        .stage_after(Action::Delivery(action.clone()), changed)
                        .await
                        .is_err()
                );
                assert!(
                    setup
                        .client
                        .stage_after(Action::Delivery(action.clone()), vec![second.id])
                        .await
                        .is_err()
                );
                let duplicate = setup
                    .client
                    .stage_after(Action::Delivery(action), original_prerequisites)
                    .await?;
                assert_eq!(duplicate.id, original.id);
                assert_eq!(duplicate.state, OperationState::Prepared);
                let lookup = original.id;
                assert_eq!(
                    setup
                        .client
                        .stored(move |db| Ok(serde_json::to_vec(&db.get(&lookup)?)?))
                        .await?,
                    payload
                );
                assert_eq!(
                    setup.evidence.lock().unwrap().mutation_count,
                    0,
                    "prerequisite changes are refused before any delivery send"
                );
                setup.client.close();
                setup.server.abort();
                drop(setup.client);
                drop(setup.key);
                std::fs::remove_dir_all(setup.dir)?;
            }
        }
        Ok(())
    }
    #[tokio::test]
    async fn mismatched_batch_or_stale_flush_is_rejected_before_write_admission() -> Result<()> {
        let setup = setup_prepaid(false, false, false).await?;
        setup.evidence.lock().unwrap().orders[1]["payment"]["budget_id"] = json!("e".repeat(64));
        let action = batch_action(false, &setup.evidence.lock().unwrap());
        assert!(setup.client.submit(Action::Delivery(action)).await.is_err());
        assert_eq!(setup.evidence.lock().unwrap().mutation_count, 0);
        setup.client.close();
        setup.server.abort();
        drop(setup.client);
        drop(setup.key);
        std::fs::remove_dir_all(setup.dir)?;
        let setup = setup_prepaid(false, true, false).await?;
        let original = setup.evidence.lock().unwrap().budget.clone();
        let batch_id = delivery_flush_batch_id(&original)?;
        setup.evidence.lock().unwrap().budget.payer =
            "0x4444444444444444444444444444444444444444".into();
        assert!(
            setup
                .client
                .submit(Action::Delivery(DeliveryAction::FlushBudget(
                    DeliveryFlushIntent {
                        budget_id: original.budget_id,
                        batch_id
                    }
                )))
                .await
                .is_err()
        );
        assert_eq!(setup.evidence.lock().unwrap().mutation_count, 0);
        setup.client.close();
        setup.server.abort();
        drop(setup.client);
        drop(setup.key);
        std::fs::remove_dir_all(setup.dir)?;
        Ok(())
    }
}
