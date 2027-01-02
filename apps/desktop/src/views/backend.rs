//! Background worker connecting Vibeface Desktop to the personal network via
//! `vibeface_client::Client` for persistent Bots, Tickets, and Devices, with per-Bot opt-in
//! local HTTPS direct fallback (memory-only keys, scoped continuity, and once-only `bot_import_turn`
//! / `bot_import_status` replication on reconnect).
mod governance;

use crate::{
    host::DesktopHost,
    ui::{
        BotDirectEndpoint, DesktopState, DirectFallbackMode, FrozenWrite, FrozenWritePayload,
        PendingDirectTurn, WriteKey, WriteStatus,
    },
    views::bots_state::{
        BotDecideReconcile, BotUpdateReconcile, OlderRefreshTargets, ThreadMergeMode,
        TicketSyncGrace, begin_manual_retry, begin_new_write, begin_reconcile,
        build_direct_context, build_import_turn_request, discard_write_if_allowed,
        finish_reconcile_failed, finish_reconcile_not_found, finish_write_err, finish_write_ok,
        mark_in_flight_uncertain, merge_bot_list, merge_bot_profile, merge_bot_thread_with_mode,
        merge_live_bot_thread, next_older_refresh_cursor, recent_thread_snapshot,
        reconcile_bot_create_match, reconcile_bot_decide_match, reconcile_bot_send_match,
        reconcile_bot_update_match, reconcile_proposal_writes, reconcile_ticket_match, short_id,
        should_poll_active, ticket_rejection_message, turn_ids_in_thread, validate_direct_text,
        validate_https_endpoint,
    },
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    runtime::Handle,
    sync::{broadcast, mpsc, watch},
    task::JoinHandle,
};
use vibeface_bridge::platform::privatefs;
use vibeface_client::{
    BotProfile, BotThread, ChatMessage, Client, ClientKey, Refused, TicketState, replay::Vector,
};
use zeroize::Zeroizing;

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const MAX_CONSECUTIVE_POLLS: u32 = 60;
const DEFAULT_THREAD_LIMIT: usize = 50;

#[derive(Clone)]
pub enum Command {
    Refresh,
    RefreshBots,
    SelectBot(String),
    LoadBotThread {
        bot_id: String,
        before: Option<String>,
        limit: Option<usize>,
    },
    SubmitWrite {
        payload: FrozenWritePayload,
        network_generation: u64,
    },
    ReconcileWrite(WriteKey),
    RetryWrite(WriteKey),
    DiscardWrite(WriteKey),
    SetTicketFilter(Option<TicketState>),
    SelectTicket(String),
    LoadTicketLogs {
        ticket_id: String,
        tail: bool,
    },
    AuthorizeBotDirect {
        network_generation: u64,
        bot_id: String,
        base_url: String,
        model: String,
        api_key: Zeroizing<String>,
        mode: DirectFallbackMode,
    },
    ClearBotDirectKey {
        bot_id: String,
    },
    SetBotDirectMode {
        bot_id: String,
        mode: DirectFallbackMode,
    },
    SendBotDirectChat {
        network_generation: u64,
        bot_id: String,
        endpoint: BotDirectEndpoint,
        content: String,
    },
    SyncBotDirectTurns {
        bot_id: String,
    },
    NodeSettings {
        node: String,
        action: crate::views::node_settings::SettingsAction,
    },
    CreateInvite,
    RefreshJoins,
    CompareJoin(String),
    RejectJoin(String),
    ApproveJoin {
        id: String,
        code: String,
        manage: bool,
    },
    Govern {
        network_generation: u64,
        command: crate::views::governance::GovernanceCommand,
    },
}

/// The backend can be busy before it publishes an in-flight snapshot. Reserve the key
/// synchronously on the UI thread until the backend has published its final state.
#[derive(Default)]
pub(crate) struct WriteQueue(BTreeSet<(u64, WriteKey)>);

impl WriteQueue {
    pub(crate) fn submit(
        &mut self,
        tx: &mpsc::UnboundedSender<Command>,
        network_generation: u64,
        payload: FrozenWritePayload,
    ) -> Result<(), String> {
        let key = (network_generation, payload.write_key());
        if !self.0.insert(key.clone()) {
            return Ok(());
        }
        if tx
            .send(Command::SubmitWrite {
                payload,
                network_generation,
            })
            .is_err()
        {
            self.0.remove(&key);
            return Err("后台连接已关闭，操作未发出。".into());
        }
        Ok(())
    }

    pub(crate) fn reserve_direct(&mut self, generation: u64, bot_id: &str) -> bool {
        self.0
            .insert((generation, WriteKey::BotSend(bot_id.to_owned())))
    }

    pub(crate) fn processed(&mut self, generation: u64, key: WriteKey) {
        self.0.remove(&(generation, key));
    }
}

#[derive(Clone, Debug)]
pub enum Event {
    Notice {
        text: String,
        error: bool,
    },
    StateUpdated,
    WriteProcessed(u64, WriteKey),
    BotCreated {
        bot_id: String,
        call_ref: String,
    },
    BotUpdated {
        bot_id: String,
        call_ref: String,
    },
    BotMessageAccepted {
        bot_id: String,
        call_ref: String,
    },
    BotSendFailed {
        bot_id: String,
        call_ref: String,
        refused: bool,
        error: String,
    },
    BotProposalDecided {
        bot_id: String,
        proposal_id: String,
        call_ref: String,
    },
    TicketDetailLoaded {
        ticket_id: String,
    },
    TicketCreated {
        ticket_id: String,
        call_ref: String,
    },
    TicketRetried {
        source_ticket_id: String,
        new_ticket_id: String,
        call_ref: String,
    },
    BotDirectTurnCompleted {
        bot_id: String,
    },
    WriteDiscarded(WriteKey),
    GovernanceDone {
        generation: u64,
        text: Option<String>,
        error: bool,
    },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct DirectFallbackStore {
    #[serde(default)]
    scopes: BTreeMap<String, ScopedDirectStore>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ScopedDirectStore {
    #[serde(default)]
    bots: Vec<BotProfile>,
    #[serde(default)]
    per_bot: BTreeMap<String, PersistedBotDirect>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedBotDirect {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    endpoint: Option<BotDirectEndpoint>,
    #[serde(default)]
    mode: DirectFallbackMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recent_thread: Option<BotThread>,
    #[serde(default)]
    pending_turns: Vec<PendingDirectTurn>,
}

fn scope_storage_key(network_id: &str, device_id: &str) -> String {
    serde_json::to_string(&(network_id, device_id))
        .unwrap_or_else(|_| format!("{network_id}::{device_id}"))
}

pub struct Backend {
    host: DesktopHost,
    profile_dir: PathBuf,
    client: Option<Client>,
    identity: Option<ClientKey>,
    pushes: Option<broadcast::Receiver<Value>>,
    state: DesktopState,
    direct_keys: BTreeMap<(String, String, String), Zeroizing<String>>,
    direct_store: DirectFallbackStore,
    direct_store_unreadable: bool,
    recent_bot_writes: BTreeMap<String, BotProfile>,
    bot_list_seq: u64,
    bot_thread_seq: BTreeMap<String, u64>,
    ticket_list_seq: u64,
    poll_ticks: u32,
    sync_grace: TicketSyncGrace,
    /// Logs asked for while the selected ticket was still syncing.
    syncing_ticket_logs: Option<bool>,
    hidden_recoveries: BTreeMap<String, String>,
    /// The connected Node was removed; keep trying the other member Nodes.
    moving: bool,
    events: mpsc::UnboundedSender<Event>,
    snapshots: watch::Sender<Arc<DesktopState>>,
}

pub type BackendHandle = (
    mpsc::UnboundedSender<Command>,
    mpsc::UnboundedReceiver<Event>,
    watch::Receiver<Arc<DesktopState>>,
    watch::Sender<bool>,
    JoinHandle<()>,
);

impl Backend {
    pub fn spawn(host: DesktopHost, handle: &Handle, _credential_base: String) -> BackendHandle {
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let initial = DesktopState {
            status_label: "未连接".into(),
            host_snapshot: Some(host.snapshot()),
            ..Default::default()
        };
        let (snap_tx, snap_rx) = watch::channel(Arc::new(initial.clone()));
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let profile_dir = host.profile_dir().to_path_buf();

        let task = handle.spawn(async move {
            let mut backend = Self {
                host,
                profile_dir,
                client: None,
                identity: None,
                pushes: None,
                state: initial,
                direct_keys: BTreeMap::new(),
                direct_store: DirectFallbackStore::default(),
                direct_store_unreadable: false,
                recent_bot_writes: BTreeMap::new(),
                bot_list_seq: 0,
                bot_thread_seq: BTreeMap::new(),
                ticket_list_seq: 0,
                poll_ticks: 0,
                sync_grace: TicketSyncGrace::default(),
                syncing_ticket_logs: None,
                hidden_recoveries: BTreeMap::new(),
                moving: false,
                events: event_tx,
                snapshots: snap_tx,
            };
            backend.load_direct_store();
            backend.publish();

            let mut poll_timer = tokio::time::interval(POLL_INTERVAL);
            poll_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

            let mut reconnect_after = 0u32;
            let mut reconnect_delay = 1u32;
            loop {
                let has_pushes = backend.pushes.is_some();
                tokio::select! {
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                    }
                    Some(cmd) = cmd_rx.recv() => {
                        backend.poll_ticks = 0;
                        let submitted = match &cmd {
                            Command::SubmitWrite { payload, network_generation } => Some((*network_generation, payload.write_key())),
                            Command::SendBotDirectChat { network_generation, bot_id, .. } =>
                                Some((*network_generation, WriteKey::BotSend(bot_id.clone()))),
                            _ => None,
                        };
                        if let Err(err) = backend.handle(cmd).await {
                            let message = format!("{err:#}");
                            backend.state.last_error = Some(message.clone());
                            let _ = backend.events.send(Event::Notice {
                                text: message,
                                error: true,
                            });
                        }
                        backend.state.host_snapshot = Some(backend.host.snapshot());
                        backend.publish();
                        if let Some((generation, key)) = submitted {
                            let _ = backend.events.send(Event::WriteProcessed(generation, key));
                        }
                    }
                    push = recv_push(&mut backend.pushes), if has_pushes => {
                        backend.handle_push(push).await;
                        backend.publish();
                    }
                    _ = poll_timer.tick() => {
                        if !backend.state.connected && (backend.moving || backend.state.bot_direct.values().any(|d| !d.pending_turns.is_empty() && !d.unsaved)) {
                            if reconnect_after > 0 {
                                reconnect_after -= 1;
                            } else {
                                if backend.ensure_client().await.is_err() {
                                    reconnect_after = reconnect_delay;
                                    reconnect_delay = (reconnect_delay * 2).min(30);
                                } else {
                                    if std::mem::take(&mut backend.moving)
                                        && let Some(client) = &backend.client
                                        && let Ok(nodes) = client.nodes().await
                                    {
                                        backend.state.nodes = nodes;
                                    }
                                    backend.refresh_live_state(true).await;
                                }
                                backend.publish();
                            }
                        } else {
                            reconnect_after = 0;
                            reconnect_delay = 1;
                        }
                        if should_poll_active(&backend.state) && backend.poll_ticks < MAX_CONSECUTIVE_POLLS {
                            backend.poll_ticks += 1;
                            backend.refresh_live_state(true).await;
                            backend.publish();
                        } else if backend.state.syncing_ticket.is_some() {
                            if let Some(client) = backend.client.clone() {
                                backend.refresh_syncing_ticket(&client).await;
                            }
                            backend.publish();
                        } else if backend.sync_grace.update_settling(&mut backend.state, Instant::now()) {
                            backend.publish();
                        }
                    }
                }
            }
            let _ = backend.host.shutdown().await;
        });

        (cmd_tx, event_rx, snap_rx, stop_tx, task)
    }

    fn publish(&mut self) {
        self.sync_grace
            .update_settling(&mut self.state, Instant::now());
        let _ = self.snapshots.send(Arc::new(self.state.clone()));
        let _ = self.events.send(Event::StateUpdated);
    }

    fn direct_store_file(&self) -> PathBuf {
        self.profile_dir.join("bot-direct-fallback.json")
    }

    fn load_direct_store(&mut self) {
        let path = self.direct_store_file();
        match std::fs::read(path) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(store) => self.direct_store = store,
                Err(_) => self.direct_store_unreadable = true,
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => self.direct_store_unreadable = true,
        }
    }

    fn save_direct_store(&self) -> Result<()> {
        ensure!(
            !self.direct_store_unreadable,
            "本机对话读取失败，已停止写入。"
        );
        privatefs::create_dir(&self.profile_dir)?;
        let bytes = serde_json::to_vec_pretty(&self.direct_store)?;
        privatefs::write_atomic(&self.direct_store_file(), &bytes)?;
        Ok(())
    }

    fn current_scope(&self) -> Option<(String, String)> {
        Some((
            self.state.network_id.clone()?,
            self.state.client_device_id.clone()?,
        ))
    }

    fn hydrate_direct_scope(&mut self) {
        let Some((net, dev)) = self.current_scope() else {
            return;
        };
        let skey = scope_storage_key(&net, &dev);
        let Some(scoped) = self.direct_store.scopes.get(&skey).cloned() else {
            return;
        };
        if self.state.bots.is_empty() && !scoped.bots.is_empty() {
            self.state.bots = scoped.bots;
            if self.state.selected_bot_id.is_none() {
                self.state.selected_bot_id = self.state.bots.first().map(|b| b.bot_id.clone());
            }
        }
        for (bot_id, persisted) in scoped.per_bot {
            if !self.state.bot_threads.contains_key(&bot_id)
                && let Some(recent) = persisted.recent_thread
                && recent.bot.bot_id == bot_id
            {
                self.state.bot_threads.insert(bot_id.clone(), recent);
                self.state.cached_bot_threads.insert(bot_id.clone());
            }
            let key_loaded =
                self.direct_keys
                    .contains_key(&(net.clone(), dev.clone(), bot_id.clone()));
            let entry = self.state.bot_direct.entry(bot_id).or_default();
            entry.endpoint = persisted.endpoint;
            entry.mode = persisted.mode;
            entry.key_loaded = key_loaded;
            entry.pending_turns = persisted.pending_turns;
        }
    }

    fn remember_bots_in_direct_store(&mut self) {
        let Some((net, dev)) = self.current_scope() else {
            return;
        };
        let skey = scope_storage_key(&net, &dev);
        let scoped = self.direct_store.scopes.entry(skey).or_default();
        let live_ids: HashSet<&str> = self.state.bots.iter().map(|b| b.bot_id.as_str()).collect();
        let mut merged = self.state.bots.clone();
        for cached in &scoped.bots {
            if !live_ids.contains(cached.bot_id.as_str())
                && scoped
                    .per_bot
                    .get(&cached.bot_id)
                    .is_some_and(|p| !p.pending_turns.is_empty() || p.endpoint.is_some())
            {
                merged.push(cached.clone());
            }
        }
        self.state.bots.clone_from(&merged);
        if scoped.bots != merged {
            scoped.bots = merged;
            let _ = self.save_direct_store();
        }
    }

    fn remember_thread_in_direct_store(&mut self, bot_id: &str, thread: &BotThread) {
        let Some((net, dev)) = self.current_scope() else {
            return;
        };
        let skey = scope_storage_key(&net, &dev);
        let recent = recent_thread_snapshot(thread);
        let scoped = self.direct_store.scopes.entry(skey).or_default();
        let entry = scoped.per_bot.entry(bot_id.to_owned()).or_default();
        if entry.recent_thread.as_ref() != Some(&recent) {
            entry.recent_thread = Some(recent);
            let _ = self.save_direct_store();
        }
    }

    async fn sync_all_pending_direct_turns(&mut self, client: &Client) {
        let bot_ids: Vec<String> = self
            .state
            .bot_direct
            .iter()
            .filter(|(_, d)| !d.pending_turns.is_empty() && !d.syncing)
            .map(|(id, _)| id.clone())
            .collect();
        for bot_id in bot_ids {
            self.sync_bot_direct_turns(client, &bot_id).await;
        }
    }

    async fn sync_bot_direct_turns(&mut self, client: &Client, bot_id: &str) {
        let Some((net, dev)) = self.current_scope() else {
            return;
        };
        let Some(connected_node_id) = self.state.connected_node_id.clone() else {
            return;
        };
        if !client.connection().is_open() {
            return;
        }
        if self
            .state
            .bot_direct
            .get(bot_id)
            .is_none_or(|d| d.pending_turns.is_empty() || d.syncing || d.unsaved)
        {
            return;
        }

        let skey = scope_storage_key(&net, &dev);
        if let Some(d) = self.state.bot_direct.get_mut(bot_id) {
            d.syncing = true;
            d.sync_error = None;
        }
        self.publish();

        loop {
            if !client.connection().is_open()
                || self.current_scope().as_ref() != Some(&(net.clone(), dev.clone()))
            {
                break;
            }
            let Some(pair) = self
                .direct_store
                .scopes
                .get(&skey)
                .and_then(|s| s.per_bot.get(bot_id))
                .and_then(|p| p.pending_turns.first())
                .cloned()
            else {
                break;
            };

            let req = build_import_turn_request(bot_id, &pair);
            let already_stored = if let Some(issuer) = pair.issuer_node_id.clone() {
                match client.bot_import_status(&req).await {
                    Ok(ack) if ack.stored => true,
                    Ok(_) => {
                        if issuer != connected_node_id {
                            if let Some(d) = self.state.bot_direct.get_mut(bot_id) {
                                d.sync_error = Some(format!(
                                    "等待原受理节点 {} 确认同步，避免重复导入。",
                                    short_id(&issuer)
                                ));
                            }
                            break;
                        }
                        false
                    }
                    Err(err) => {
                        if let Some(d) = self.state.bot_direct.get_mut(bot_id) {
                            d.sync_error = Some(format!("核对本机对话同步状态失败：{err:#}"));
                        }
                        break;
                    }
                }
            } else {
                // Record the issuing Node durably BEFORE sending `bot_import_turn` so any
                // interrupted write always reconciles via `bot_import_status` on reconnect.
                if let Some(front) = self
                    .direct_store
                    .scopes
                    .get_mut(&skey)
                    .and_then(|s| s.per_bot.get_mut(bot_id))
                    .and_then(|p| p.pending_turns.first_mut())
                    && front.call_ref == pair.call_ref
                {
                    front.issuer_node_id = Some(connected_node_id.clone());
                }
                if let Err(err) = self.save_direct_store() {
                    if let Some(front) = self
                        .direct_store
                        .scopes
                        .get_mut(&skey)
                        .and_then(|s| s.per_bot.get_mut(bot_id))
                        .and_then(|p| p.pending_turns.first_mut())
                    {
                        front.issuer_node_id = None;
                    }
                    if let Some(d) = self.state.bot_direct.get_mut(bot_id) {
                        d.sync_error = Some(format!("写入同步记录失败，已中止导入：{err:#}"));
                    }
                    break;
                }
                if let Some(d) = self.state.bot_direct.get_mut(bot_id)
                    && let Some(front) = d.pending_turns.first_mut()
                    && front.call_ref == pair.call_ref
                {
                    front.issuer_node_id = Some(connected_node_id.clone());
                }
                false
            };

            if !already_stored && let Err(err) = client.bot_import_turn(&req).await {
                if let Some(d) = self.state.bot_direct.get_mut(bot_id) {
                    d.sync_error = Some(format!("导入本机对话到节点失败：{err:#}"));
                }
                break;
            }

            let refreshed = self
                .fetch_bot_thread_read_only(
                    client,
                    bot_id,
                    None,
                    Some(DEFAULT_THREAD_LIMIT),
                    OlderRefreshTargets::for_background_poll(),
                )
                .await;
            // The client verified the exact receipt. The newest page need not contain this turn.
            if refreshed.is_err() {
                if let Some(d) = self.state.bot_direct.get_mut(bot_id) {
                    d.sync_error = Some("等待节点同步最新对话。".into());
                }
                break;
            }

            if let Some(persisted) = self
                .direct_store
                .scopes
                .get_mut(&skey)
                .and_then(|s| s.per_bot.get_mut(bot_id))
                && persisted
                    .pending_turns
                    .first()
                    .is_some_and(|p| p.call_ref == pair.call_ref)
            {
                let removed = persisted.pending_turns.remove(0);
                let remaining = persisted.pending_turns.clone();
                if let Err(err) = self.save_direct_store() {
                    if let Some(p) = self
                        .direct_store
                        .scopes
                        .get_mut(&skey)
                        .and_then(|s| s.per_bot.get_mut(bot_id))
                    {
                        p.pending_turns.insert(0, removed);
                    }
                    if let Some(d) = self.state.bot_direct.get_mut(bot_id) {
                        d.sync_error = Some(format!("更新本机待同步队列失败：{err:#}"));
                    }
                    break;
                }
                if let Some(d) = self.state.bot_direct.get_mut(bot_id) {
                    d.pending_turns = remaining;
                    d.sync_error = None;
                }
                self.publish();
            } else {
                break;
            }
        }

        if let Some(d) = self.state.bot_direct.get_mut(bot_id) {
            d.syncing = false;
        }
        self.publish();
    }

    fn handle_disconnect(&mut self) {
        self.client = None;
        self.identity = None;
        self.state.last_invite_link = None;
        self.state.pending_joins.clear();
        self.state.governance = None;
        self.pushes = None;
        self.state.connected = false;
        self.state.status_label = "已断开".into();
        self.state.refreshing = false;
        self.state.bots_loading = false;
        self.state.tickets_loading = false;
        self.state.syncing_ticket = None;
        mark_in_flight_uncertain(&mut self.state.writes, "连接已断开，操作结果未确认。");
    }

    async fn ensure_client(&mut self) -> Result<Client> {
        if let Some(client) = &self.client {
            if client.connection().is_open() {
                return Ok(client.clone());
            }
            self.handle_disconnect();
        }
        let key_dir = self.host.client_storage_dir();
        let passphrase = match std::env::var_os("VIBEFACE_CLIENT_PASSPHRASE_FILE") {
            Some(path) => {
                zeroize::Zeroizing::new(String::from_utf8(privatefs::read_private_bounded(
                    &PathBuf::from(path),
                    1024,
                    "client key passphrase file",
                )?)?)
            }
            None => zeroize::Zeroizing::new(
                std::env::var("VIBEFACE_CLIENT_PASSPHRASE").unwrap_or_default(),
            ),
        };
        let mut key = ClientKey::open(&key_dir, passphrase.trim_end_matches(['\r', '\n']))
            .context("桌面客户端身份尚未解锁；请先通过配对或 CLI 加入个人网络。")?;
        let endpoint = key.remembered_endpoint()?;
        let next_network_id = key.network_id().map(str::to_owned);
        let next_device_id = Some(key.device_id().to_owned());
        let next_node_id = Some(endpoint.node_id().to_owned());
        let was_connected = self.state.connected;

        let scope_changed = (self.state.network_id.is_some()
            && self.state.network_id != next_network_id)
            || (self.state.client_device_id.is_some()
                && self.state.client_device_id != next_device_id);
        if scope_changed {
            self.direct_keys.clear();
            self.state.clear_network_scoped(
                next_network_id.clone(),
                next_device_id.clone(),
                next_node_id.clone(),
            );
            self.recent_bot_writes.clear();
            self.sync_grace = TicketSyncGrace::default();
            self.bot_thread_seq.clear();
            self.hydrate_direct_scope();
        } else {
            let first_scope = self.state.network_id.is_none() && next_network_id.is_some();
            self.state.network_id = next_network_id;
            self.state.client_device_id = next_device_id;
            self.state.connected_node_id = next_node_id;
            if first_scope {
                self.hydrate_direct_scope();
            }
        }

        let (connection, endpoint) = match key.resume().await {
            Ok(reached) => reached,
            Err(_) if key.is_moving() => {
                self.moving = true;
                anyhow::bail!("所连的节点已被移出，暂时连不上其他节点。稍后会自动重试。");
            }
            Err(error) => return Err(error),
        };
        self.state.connected_node_id = Some(endpoint.node_id().to_owned());
        let client = Client::new(connection);
        let _ = client.subscribe(&Vector::default(), None).await;
        self.pushes = Some(client.connection().subscribe());
        self.state.connected = true;
        self.state.status_label = format!(
            "在线 · {}",
            &endpoint.node_id()[..endpoint.node_id().len().min(8)]
        );
        self.identity = Some(key);
        self.client = Some(client.clone());
        self.read_governance(true).await;
        if !was_connected {
            self.sync_all_pending_direct_turns(&client).await;
        }
        Ok(client)
    }

    /// A channel the Node dropped. When that Node was removed, the next poll moves to another.
    async fn dropped(&mut self) {
        let key = self.identity.take();
        self.handle_disconnect();
        if let Some(key) = key
            && key.must_move().await
        {
            self.moving = true;
            self.state.status_label = "正在改连其他节点".into();
        }
    }

    async fn handle_push(&mut self, push: Result<Value, broadcast::error::RecvError>) {
        match push {
            Ok(payload) => {
                if payload["type"].as_str() == Some("disconnected") {
                    self.dropped().await;
                    return;
                }
                self.poll_ticks = 0;
                if matches!(
                    payload["payload"]["type"].as_str(),
                    Some("changed" | "resync")
                ) {
                    self.refresh_governance().await;
                }
                self.refresh_live_state(false).await;
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                self.poll_ticks = 0;
                self.refresh_governance().await;
                self.refresh_live_state(false).await;
            }
            Err(broadcast::error::RecvError::Closed) => {
                self.dropped().await;
            }
        }
    }

    /// Read-only refresh triggered by pushes or bounded polling. Never starts work or retries writes.
    async fn refresh_live_state(&mut self, from_poll: bool) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if !client.connection().is_open() {
            self.dropped().await;
            return;
        }
        if (self.state.last_invite_link.is_some() || !self.state.pending_joins.is_empty())
            && let Some(key) = &self.identity
            && let Ok(mut session) = key.connect(None).await
            && let Ok(requests) = read_join_reviews(&mut session).await
        {
            self.state.pending_joins = requests;
        }
        // Core pushes a change when a member Node goes offline or returns.
        if !from_poll && let Ok(nodes) = client.nodes().await {
            self.state.nodes = nodes;
        }
        let _ = self.refresh_bots_read_only(&client).await;
        if let Some(bot_id) = self.state.selected_bot_id.clone() {
            let targets = if from_poll {
                OlderRefreshTargets::for_background_poll()
            } else {
                OlderRefreshTargets::for_explicit_refresh()
            };
            let _ = self
                .fetch_bot_thread_read_only(
                    &client,
                    &bot_id,
                    None,
                    Some(DEFAULT_THREAD_LIMIT),
                    targets,
                )
                .await;
        }
        let _ = self.refresh_tickets_read_only(&client).await;
        self.refresh_selected_ticket(&client).await;
    }

    async fn select_ticket(&mut self, client: &Client, ticket_id: String) -> Result<()> {
        let detail = match client.ticket_get(&ticket_id).await {
            Ok(detail) => detail,
            Err(err)
                if self.sync_grace.awaits_ticket(
                    &ticket_id,
                    &format!("{err:#}"),
                    Instant::now(),
                ) =>
            {
                self.state.selected_ticket = None;
                self.state.ticket_logs = None;
                self.state.syncing_ticket = Some(ticket_id);
                return Ok(());
            }
            Err(err) => {
                self.state.syncing_ticket = None;
                return Err(err);
            }
        };
        self.sync_grace.ticket_synced(&ticket_id);
        let logs = self.syncing_ticket_logs.take();
        self.state.syncing_ticket = None;
        self.state
            .ticket_details
            .insert(detail.ticket_id.clone(), detail.clone());
        self.state.selected_ticket = Some(detail);
        self.state.ticket_logs = None;
        let _ = self.events.send(Event::TicketDetailLoaded {
            ticket_id: ticket_id.clone(),
        });
        if let Some(tail) = logs {
            self.state.ticket_logs = Some(
                client
                    .ticket_logs(&ticket_id, None, Some(65536), tail)
                    .await?,
            );
        }
        Ok(())
    }

    async fn refresh_syncing_ticket(&mut self, client: &Client) {
        if let Some(ticket_id) = self.state.syncing_ticket.clone()
            && let Err(err) = self.select_ticket(client, ticket_id).await
        {
            self.syncing_ticket_logs = None;
            let message = format!("{err:#}");
            self.state.last_error = Some(message.clone());
            let _ = self.events.send(Event::Notice {
                text: message,
                error: true,
            });
        }
    }

    async fn refresh_selected_ticket(&mut self, client: &Client) {
        self.refresh_syncing_ticket(client).await;
        if let Some(ticket_id) = self.state.selected_ticket.as_ref().map(|t| &t.ticket_id)
            && let Ok(detail) = client.ticket_get(ticket_id).await
        {
            self.state
                .ticket_details
                .insert(detail.ticket_id.clone(), detail.clone());
            self.state.selected_ticket = Some(detail);
        }
    }

    async fn refresh_bots_read_only(&mut self, client: &Client) -> Result<()> {
        self.bot_list_seq = self.bot_list_seq.wrapping_add(1);
        let seq = self.bot_list_seq;
        let fetched = client.bot_list().await?;
        if seq != self.bot_list_seq {
            return Ok(());
        }
        let merged = merge_bot_list(fetched, &mut self.recent_bot_writes);
        self.state.bots = merged;
        self.remember_bots_in_direct_store();
        self.state.bots_error = None;
        self.reconcile_passive_bots();
        if let Some(selected) = self.state.selected_bot_id.as_deref()
            && !self.state.bots.iter().any(|b| b.bot_id == selected)
        {
            self.state.selected_bot_id = self.state.bots.first().map(|b| b.bot_id.clone());
        } else if self.state.selected_bot_id.is_none() {
            self.state.selected_bot_id = self.state.bots.first().map(|b| b.bot_id.clone());
        }
        Ok(())
    }

    async fn fetch_bot_thread_read_only(
        &mut self,
        client: &Client,
        bot_id: &str,
        before: Option<&str>,
        limit: Option<usize>,
        older_targets: OlderRefreshTargets,
    ) -> Result<()> {
        let entry = self.bot_thread_seq.entry(bot_id.to_owned()).or_insert(0);
        *entry = entry.wrapping_add(1);
        let seq = *entry;
        let fetched = client.bot_get(bot_id, before, limit).await?;
        if self.bot_thread_seq.get(bot_id).copied() != Some(seq) {
            return Ok(());
        }
        let covered = turn_ids_in_thread(&fetched);
        let mode = if before.is_some() {
            ThreadMergeMode::PrependOlder
        } else {
            ThreadMergeMode::Latest
        };
        let merged = merge_live_bot_thread(&mut self.state, bot_id, fetched, mode);
        merge_bot_profile(&mut self.state.bots, merged.bot.clone());
        self.remember_thread_in_direct_store(bot_id, &merged);
        self.state.bot_threads.insert(bot_id.to_owned(), merged);
        self.state.bot_thread_error.remove(bot_id);

        if before.is_none() {
            self.refresh_older_pages_for_bot(client, bot_id, seq, covered, older_targets)
                .await;
        }
        self.reconcile_passive_thread(bot_id);
        Ok(())
    }

    /// Bounded read-only refresh of already-loaded older pages containing active or targeted
    /// proposals so accepted proposals and terminal reports on older pages (>32 turns) update
    /// without starting work or altering `next_before`.
    async fn refresh_older_pages_for_bot(
        &mut self,
        client: &Client,
        bot_id: &str,
        seq: u64,
        mut covered_turn_ids: HashSet<String>,
        targets: OlderRefreshTargets,
    ) {
        let targets = targets.with_uncertain_writes(&self.state.writes, bot_id);
        let mut visited_cursors = HashSet::new();
        // Each loaded turn can supply at most one cursor. A fixed page count starves
        // the oldest proposals when multiple devices are editing a long conversation.
        let loaded = self
            .state
            .bot_threads
            .get(bot_id)
            .map_or(0, |thread| turn_ids_in_thread(thread).len());
        while visited_cursors.len() < loaded {
            if self.bot_thread_seq.get(bot_id).copied() != Some(seq) {
                break;
            }
            let Some(plan) = self.state.bot_threads.get(bot_id).and_then(|thread| {
                next_older_refresh_cursor(
                    thread,
                    &covered_turn_ids,
                    &visited_cursors,
                    &targets,
                    DEFAULT_THREAD_LIMIT,
                )
            }) else {
                break;
            };
            visited_cursors.insert(plan.before.clone());

            let Ok(older) = client
                .bot_get(bot_id, Some(&plan.before), Some(plan.limit))
                .await
            else {
                break;
            };
            if self.bot_thread_seq.get(bot_id).copied() != Some(seq) {
                break;
            }
            covered_turn_ids.extend(turn_ids_in_thread(&older));
            let merged = merge_bot_thread_with_mode(
                self.state.bot_threads.get(bot_id),
                older,
                ThreadMergeMode::PatchOlderPage {
                    before_turn_id: plan.before,
                },
            );
            merge_bot_profile(&mut self.state.bots, merged.bot.clone());
            self.state.bot_threads.insert(bot_id.to_owned(), merged);
        }
    }

    async fn refresh_tickets_read_only(&mut self, client: &Client) -> Result<()> {
        self.ticket_list_seq = self.ticket_list_seq.wrapping_add(1);
        let seq = self.ticket_list_seq;
        let fetched = client
            .ticket_list(self.state.ticket_filter, None, Some(100))
            .await?;
        if seq != self.ticket_list_seq {
            return Ok(());
        }
        self.state.tickets = fetched;
        self.reconcile_passive_tickets();
        Ok(())
    }

    /// Passive auto-resolution when a read observes that an uncertain write has already landed.
    /// Never marks a write as `reconciled = true` on absence (only explicit `ReconcileWrite` may).
    fn reconcile_passive_bots(&mut self) {
        if let Some(WriteStatus::Uncertain { frozen, .. }) =
            self.state.writes.get(&WriteKey::BotCreate)
            && let FrozenWritePayload::BotCreate(req) = &frozen.payload
            && let Some(matched) = reconcile_bot_create_match(req, &self.state.bots).cloned()
        {
            let call_ref = req.call_ref.clone();
            finish_write_ok(&mut self.state.writes, &WriteKey::BotCreate);
            self.state.selected_bot_id = Some(matched.bot_id.clone());
            let _ = self.events.send(Event::BotCreated {
                bot_id: matched.bot_id,
                call_ref,
            });
        }
        let update_keys: Vec<WriteKey> = self
            .state
            .writes
            .keys()
            .filter(|k| matches!(k, WriteKey::BotUpdate(_)))
            .cloned()
            .collect();
        for key in update_keys {
            if let Some(WriteStatus::Uncertain { frozen, .. }) = self.state.writes.get(&key)
                && let FrozenWritePayload::BotUpdate(req) = &frozen.payload
                && let Some(current) = self.state.bots.iter().find(|b| b.bot_id == req.bot_id)
            {
                match reconcile_bot_update_match(req, current) {
                    BotUpdateReconcile::Applied(profile) => {
                        let call_ref = req.call_ref.clone();
                        finish_write_ok(&mut self.state.writes, &key);
                        let _ = self.events.send(Event::BotUpdated {
                            bot_id: profile.bot_id,
                            call_ref,
                        });
                    }
                    BotUpdateReconcile::Conflict(_) => {
                        self.state.writes.insert(
                            key,
                            WriteStatus::Refused {
                                message: "其他设备已更新此 Bot，请先载入最新版本后再保存。".into(),
                            },
                        );
                    }
                    BotUpdateReconcile::NotFound => {}
                }
            }
        }
    }

    fn reconcile_passive_thread(&mut self, bot_id: &str) {
        let Some(thread) = self.state.bot_threads.get(bot_id).cloned() else {
            return;
        };
        let resolved_proposals = reconcile_proposal_writes(&mut self.state.writes, bot_id, &thread);
        for (proposal_id, result) in resolved_proposals {
            if result == BotDecideReconcile::Conflict {
                let _ = self.events.send(Event::Notice {
                    text: "这张草稿已由其他请求处理，请查看最新工单状态。".into(),
                    error: true,
                });
                continue;
            }
            let _ = self.events.send(Event::BotProposalDecided {
                bot_id: bot_id.to_owned(),
                proposal_id,
                call_ref: String::new(),
            });
        }
        let send_key = WriteKey::BotSend(bot_id.to_owned());
        if let Some(WriteStatus::Uncertain { frozen, .. }) = self.state.writes.get(&send_key)
            && let FrozenWritePayload::BotSend(req) = &frozen.payload
            && reconcile_bot_send_match(req, &thread)
        {
            let call_ref = req.call_ref.clone();
            finish_write_ok(&mut self.state.writes, &send_key);
            let _ = self.events.send(Event::BotMessageAccepted {
                bot_id: bot_id.to_owned(),
                call_ref,
            });
        }
        let update_key = WriteKey::BotUpdate(bot_id.to_owned());
        if let Some(WriteStatus::Uncertain { frozen, .. }) = self.state.writes.get(&update_key)
            && let FrozenWritePayload::BotUpdate(req) = &frozen.payload
        {
            match reconcile_bot_update_match(req, &thread.bot) {
                BotUpdateReconcile::Applied(profile) => {
                    let call_ref = req.call_ref.clone();
                    finish_write_ok(&mut self.state.writes, &update_key);
                    let _ = self.events.send(Event::BotUpdated {
                        bot_id: profile.bot_id,
                        call_ref,
                    });
                }
                BotUpdateReconcile::Conflict(_) => {
                    self.state.writes.insert(
                        update_key,
                        WriteStatus::Refused {
                            message: "其他设备已更新此 Bot，请先载入最新版本后再保存。".into(),
                        },
                    );
                }
                BotUpdateReconcile::NotFound => {}
            }
        }
    }

    fn reconcile_passive_tickets(&mut self) {
        let ticket_keys: Vec<WriteKey> = self
            .state
            .writes
            .keys()
            .filter(|k| matches!(k, WriteKey::TicketCreate | WriteKey::TicketRetry(_)))
            .cloned()
            .collect();
        for key in ticket_keys {
            let matched = match self.state.writes.get(&key) {
                Some(WriteStatus::Uncertain { frozen, .. }) => match &frozen.payload {
                    FrozenWritePayload::TicketCreate(req) => {
                        reconcile_ticket_match(req, &self.state.tickets).map(|t| {
                            (
                                t.ticket_id.clone(),
                                req.call_ref.clone().unwrap_or_default(),
                                None,
                            )
                        })
                    }
                    FrozenWritePayload::TicketRetry {
                        source_ticket_id,
                        req,
                    } => reconcile_ticket_match(req, &self.state.tickets).map(|t| {
                        (
                            t.ticket_id.clone(),
                            req.call_ref.clone().unwrap_or_default(),
                            Some(source_ticket_id.clone()),
                        )
                    }),
                    _ => None,
                },
                _ => None,
            };
            if let Some((ticket_id, call_ref, source_opt)) = matched {
                finish_write_ok(&mut self.state.writes, &key);
                if let Some(source_ticket_id) = source_opt {
                    let _ = self.events.send(Event::TicketRetried {
                        source_ticket_id,
                        new_ticket_id: ticket_id,
                        call_ref,
                    });
                } else {
                    let _ = self.events.send(Event::TicketCreated {
                        ticket_id,
                        call_ref,
                    });
                }
            }
        }
    }

    async fn execute_frozen_write(&mut self, client: &Client, frozen: FrozenWrite) -> Result<()> {
        let key = frozen.payload.write_key();
        match &frozen.payload {
            FrozenWritePayload::BotCreate(req) => {
                let call_ref = req.call_ref.clone();
                match client.bot_create(req.clone()).await {
                    Ok(profile) => {
                        finish_write_ok(&mut self.state.writes, &key);
                        let bot_id = profile.bot_id.clone();
                        self.recent_bot_writes
                            .insert(bot_id.clone(), profile.clone());
                        merge_bot_profile(&mut self.state.bots, profile);
                        self.state.selected_bot_id = Some(bot_id.clone());
                        let _ = self.events.send(Event::BotCreated {
                            bot_id: bot_id.clone(),
                            call_ref,
                        });
                        let _ = self
                            .fetch_bot_thread_read_only(
                                client,
                                &bot_id,
                                None,
                                Some(DEFAULT_THREAD_LIMIT),
                                OlderRefreshTargets::for_background_poll(),
                            )
                            .await;
                        Ok(())
                    }
                    Err(err) => {
                        let is_refused = err.downcast_ref::<Refused>().is_some();
                        finish_write_err(
                            &mut self.state.writes,
                            key,
                            frozen,
                            is_refused,
                            format!("{err:#}"),
                        );
                        Err(err)
                    }
                }
            }
            FrozenWritePayload::BotUpdate(req) => {
                let call_ref = req.call_ref.clone();
                match client.bot_update(req.clone()).await {
                    Ok(profile) => {
                        finish_write_ok(&mut self.state.writes, &key);
                        self.recent_bot_writes
                            .insert(profile.bot_id.clone(), profile.clone());
                        merge_bot_profile(&mut self.state.bots, profile.clone());
                        if let Some(thread) = self.state.bot_threads.get_mut(&profile.bot_id) {
                            thread.bot = profile.clone();
                        }
                        let _ = self.events.send(Event::BotUpdated {
                            bot_id: profile.bot_id,
                            call_ref,
                        });
                        Ok(())
                    }
                    Err(err) => {
                        let is_refused = err.downcast_ref::<Refused>().is_some();
                        finish_write_err(
                            &mut self.state.writes,
                            key,
                            frozen,
                            is_refused,
                            format!("{err:#}"),
                        );
                        Err(err)
                    }
                }
            }
            FrozenWritePayload::BotSend(req) => {
                let bot_id = req.bot_id.clone();
                let call_ref = req.call_ref.clone();
                match client.bot_send(req.clone()).await {
                    Ok(thread) => {
                        finish_write_ok(&mut self.state.writes, &key);
                        self.sync_grace.expect_thread(&thread, Instant::now());
                        let merged = merge_live_bot_thread(
                            &mut self.state,
                            &bot_id,
                            thread,
                            ThreadMergeMode::Latest,
                        );
                        self.recent_bot_writes
                            .insert(merged.bot.bot_id.clone(), merged.bot.clone());
                        merge_bot_profile(&mut self.state.bots, merged.bot.clone());
                        self.state.bot_threads.insert(bot_id.clone(), merged);
                        self.state.bot_thread_error.remove(&bot_id);
                        self.reconcile_passive_thread(&bot_id);
                        self.poll_ticks = 0;
                        let _ = self
                            .events
                            .send(Event::BotMessageAccepted { bot_id, call_ref });
                        Ok(())
                    }
                    Err(err) => {
                        let is_refused = err.downcast_ref::<Refused>().is_some();
                        let message = format!("{err:#}");
                        finish_write_err(
                            &mut self.state.writes,
                            key,
                            frozen,
                            is_refused,
                            message.clone(),
                        );
                        let _ = self.events.send(Event::BotSendFailed {
                            bot_id,
                            call_ref,
                            refused: is_refused,
                            error: message,
                        });
                        Err(err)
                    }
                }
            }
            FrozenWritePayload::BotDecide(req) => {
                let bot_id = req.bot_id.clone();
                let proposal_id = req.proposal_id.clone();
                let call_ref = req.call_ref.clone();
                match client.bot_decide(req.clone()).await {
                    Ok(thread) => {
                        finish_write_ok(&mut self.state.writes, &key);
                        self.sync_grace.expect_thread(&thread, Instant::now());
                        let covered = turn_ids_in_thread(&thread);
                        let proposal_in_latest = thread
                            .messages
                            .iter()
                            .flat_map(|m| m.proposals.iter())
                            .any(|p| p.proposal_id == proposal_id);
                        let entry = self.bot_thread_seq.entry(bot_id.clone()).or_insert(0);
                        *entry = entry.wrapping_add(1);
                        let seq = *entry;

                        let merged = merge_live_bot_thread(
                            &mut self.state,
                            &bot_id,
                            thread,
                            ThreadMergeMode::Latest,
                        );
                        merge_bot_profile(&mut self.state.bots, merged.bot.clone());
                        self.state.bot_threads.insert(bot_id.clone(), merged);

                        if !proposal_in_latest {
                            self.refresh_older_pages_for_bot(
                                client,
                                &bot_id,
                                seq,
                                covered,
                                OlderRefreshTargets::for_proposal(&proposal_id),
                            )
                            .await;
                        }
                        self.reconcile_passive_thread(&bot_id);
                        self.poll_ticks = 0;
                        let _ = self.events.send(Event::BotProposalDecided {
                            bot_id,
                            proposal_id,
                            call_ref,
                        });
                        let _ = self.refresh_tickets_read_only(client).await;
                        Ok(())
                    }
                    Err(err) => {
                        let is_refused = err.downcast_ref::<Refused>().is_some();
                        let err = if is_refused
                            && req.decision == vibeface_client::BotDecision::Dispatch
                        {
                            anyhow::anyhow!(ticket_rejection_message(&err.to_string()))
                        } else {
                            err
                        };
                        finish_write_err(
                            &mut self.state.writes,
                            key,
                            frozen,
                            is_refused,
                            format!("{err:#}"),
                        );
                        Err(err)
                    }
                }
            }
            FrozenWritePayload::TicketCreate(req) => {
                let call_ref = req.call_ref.clone().unwrap_or_default();
                match client.ticket_create(req.clone()).await {
                    Ok(detail) => {
                        finish_write_ok(&mut self.state.writes, &key);
                        let new_id = detail.ticket_id.clone();
                        self.state
                            .ticket_details
                            .insert(new_id.clone(), detail.clone());
                        self.state.selected_ticket = Some(detail);
                        self.state.syncing_ticket = None;
                        self.sync_grace.expect_ticket(&new_id, Instant::now());
                        self.state.ticket_logs = None;
                        let _ = self.refresh_tickets_read_only(client).await;
                        let _ = self.events.send(Event::TicketCreated {
                            ticket_id: new_id.clone(),
                            call_ref,
                        });
                        let _ = self.events.send(Event::Notice {
                            text: format!("已创建工单 {new_id}"),
                            error: false,
                        });
                        Ok(())
                    }
                    Err(err) => {
                        let is_refused = err.downcast_ref::<Refused>().is_some();
                        let err = if is_refused {
                            anyhow::anyhow!(ticket_rejection_message(&err.to_string()))
                        } else {
                            err
                        };
                        finish_write_err(
                            &mut self.state.writes,
                            key,
                            frozen,
                            is_refused,
                            format!("{err:#}"),
                        );
                        Err(err)
                    }
                }
            }
            FrozenWritePayload::TicketRetry {
                source_ticket_id,
                req,
            } => {
                let source_ticket_id = source_ticket_id.clone();
                let call_ref = req.call_ref.clone().unwrap_or_default();
                match client.ticket_create(req.clone()).await {
                    Ok(detail) => {
                        finish_write_ok(&mut self.state.writes, &key);
                        let new_id = detail.ticket_id.clone();
                        self.state
                            .ticket_details
                            .insert(new_id.clone(), detail.clone());
                        self.state.selected_ticket = Some(detail);
                        self.state.syncing_ticket = None;
                        self.sync_grace.expect_ticket(&new_id, Instant::now());
                        self.state.ticket_logs = None;
                        let _ = self.refresh_tickets_read_only(client).await;
                        let _ = self.events.send(Event::TicketRetried {
                            source_ticket_id,
                            new_ticket_id: new_id.clone(),
                            call_ref,
                        });
                        let _ = self.events.send(Event::Notice {
                            text: format!("已创建重试工单 {new_id}"),
                            error: false,
                        });
                        Ok(())
                    }
                    Err(err) => {
                        let is_refused = err.downcast_ref::<Refused>().is_some();
                        let err = if is_refused {
                            anyhow::anyhow!(ticket_rejection_message(&err.to_string()))
                        } else {
                            err
                        };
                        finish_write_err(
                            &mut self.state.writes,
                            key,
                            frozen,
                            is_refused,
                            format!("{err:#}"),
                        );
                        Err(err)
                    }
                }
            }
            FrozenWritePayload::TicketCancel { ticket_id, reason } => {
                let ticket_id = ticket_id.clone();
                match client.ticket_cancel(&ticket_id, reason.as_deref()).await {
                    Ok(detail) => {
                        finish_write_ok(&mut self.state.writes, &key);
                        self.state
                            .ticket_details
                            .insert(detail.ticket_id.clone(), detail.clone());
                        if self
                            .state
                            .selected_ticket
                            .as_ref()
                            .is_some_and(|t| t.ticket_id == detail.ticket_id)
                        {
                            self.state.selected_ticket = Some(detail);
                        }
                        let _ = self.refresh_tickets_read_only(client).await;
                        if let Some(bot_id) = self.state.selected_bot_id.clone() {
                            let _ = self
                                .fetch_bot_thread_read_only(
                                    client,
                                    &bot_id,
                                    None,
                                    Some(DEFAULT_THREAD_LIMIT),
                                    OlderRefreshTargets::for_ticket(&ticket_id),
                                )
                                .await;
                        }
                        Ok(())
                    }
                    Err(err) => {
                        let is_refused = err.downcast_ref::<Refused>().is_some();
                        finish_write_err(
                            &mut self.state.writes,
                            key,
                            frozen,
                            is_refused,
                            format!("{err:#}"),
                        );
                        Err(err)
                    }
                }
            }
        }
    }

    /// Explicit read-only receipt/target/ref query before permitting any manual retry.
    async fn reconcile_write(&mut self, key: WriteKey) -> Result<()> {
        let client = self.ensure_client().await?;
        if !self.state.writes.contains_key(&key) {
            return Ok(());
        }
        let frozen = begin_reconcile(&mut self.state.writes, &key, self.state.network_generation)
            .map_err(anyhow::Error::msg)?;
        self.publish();

        let connected_node = self.state.connected_node_id.clone();
        match &frozen.payload {
            FrozenWritePayload::BotCreate(req) => {
                if let Err(err) = self.refresh_bots_read_only(&client).await {
                    finish_reconcile_failed(&mut self.state.writes, &key, format!("{err:#}"));
                    return Ok(());
                }
                if !self.state.writes.contains_key(&key) {
                    let _ = self.events.send(Event::Notice {
                        text: "已核对确认：Bot 已成功创建。".into(),
                        error: false,
                    });
                    return Ok(());
                }
                if let Some(matched) = reconcile_bot_create_match(req, &self.state.bots).cloned() {
                    finish_write_ok(&mut self.state.writes, &key);
                    self.state.selected_bot_id = Some(matched.bot_id.clone());
                    let _ = self.events.send(Event::BotCreated {
                        bot_id: matched.bot_id,
                        call_ref: req.call_ref.clone(),
                    });
                    let _ = self.events.send(Event::Notice {
                        text: "已核对确认：Bot 已成功创建。".into(),
                        error: false,
                    });
                } else {
                    finish_reconcile_not_found(
                        &mut self.state.writes,
                        &key,
                        connected_node.as_deref(),
                        None,
                    );
                }
            }
            FrozenWritePayload::BotUpdate(req) => {
                if let Err(err) = self
                    .fetch_bot_thread_read_only(
                        &client,
                        &req.bot_id,
                        None,
                        Some(DEFAULT_THREAD_LIMIT),
                        OlderRefreshTargets::for_background_poll(),
                    )
                    .await
                {
                    finish_reconcile_failed(&mut self.state.writes, &key, format!("{err:#}"));
                    return Ok(());
                }
                if !self.state.writes.contains_key(&key) {
                    let _ = self.events.send(Event::Notice {
                        text: "已核对确认：Bot 设置已保存。".into(),
                        error: false,
                    });
                    return Ok(());
                }
                if matches!(
                    self.state.writes.get(&key),
                    Some(WriteStatus::Refused { .. })
                ) {
                    return Ok(());
                }
                let current = self
                    .state
                    .bot_threads
                    .get(&req.bot_id)
                    .map(|t| &t.bot)
                    .or_else(|| self.state.bots.iter().find(|b| b.bot_id == req.bot_id));
                match current.map(|profile| reconcile_bot_update_match(req, profile)) {
                    Some(BotUpdateReconcile::Applied(profile)) => {
                        finish_write_ok(&mut self.state.writes, &key);
                        let _ = self.events.send(Event::BotUpdated {
                            bot_id: profile.bot_id,
                            call_ref: req.call_ref.clone(),
                        });
                        let _ = self.events.send(Event::Notice {
                            text: "已核对确认：Bot 设置已保存。".into(),
                            error: false,
                        });
                    }
                    Some(BotUpdateReconcile::Conflict(_)) => {
                        self.state.writes.insert(
                            key,
                            WriteStatus::Refused {
                                message: "其他设备已更新此 Bot，请先载入最新版本后再保存。".into(),
                            },
                        );
                    }
                    Some(BotUpdateReconcile::NotFound) => {
                        finish_reconcile_not_found(
                            &mut self.state.writes,
                            &key,
                            connected_node.as_deref(),
                            None,
                        );
                    }
                    None => {
                        finish_reconcile_failed(
                            &mut self.state.writes,
                            &key,
                            "未查到该 Bot 的当前资料，请稍后再试。".into(),
                        );
                    }
                }
            }
            FrozenWritePayload::BotSend(req) => {
                if let Err(err) = self
                    .fetch_bot_thread_read_only(
                        &client,
                        &req.bot_id,
                        None,
                        Some(DEFAULT_THREAD_LIMIT),
                        OlderRefreshTargets::for_background_poll(),
                    )
                    .await
                {
                    finish_reconcile_failed(&mut self.state.writes, &key, format!("{err:#}"));
                    return Ok(());
                }
                if !self.state.writes.contains_key(&key) {
                    let _ = self.events.send(Event::Notice {
                        text: "已核对确认：消息已送达。".into(),
                        error: false,
                    });
                    return Ok(());
                }
                let found = self
                    .state
                    .bot_threads
                    .get(&req.bot_id)
                    .is_some_and(|t| reconcile_bot_send_match(req, t));
                if found {
                    finish_write_ok(&mut self.state.writes, &key);
                    let _ = self.events.send(Event::BotMessageAccepted {
                        bot_id: req.bot_id.clone(),
                        call_ref: req.call_ref.clone(),
                    });
                    let _ = self.events.send(Event::Notice {
                        text: "已核对确认：消息已送达。".into(),
                        error: false,
                    });
                } else {
                    finish_reconcile_not_found(
                        &mut self.state.writes,
                        &key,
                        connected_node.as_deref(),
                        None,
                    );
                }
            }
            FrozenWritePayload::BotDecide(req) => {
                if let Err(err) = self
                    .fetch_bot_thread_read_only(
                        &client,
                        &req.bot_id,
                        None,
                        Some(DEFAULT_THREAD_LIMIT),
                        OlderRefreshTargets::for_proposal(&req.proposal_id),
                    )
                    .await
                {
                    finish_reconcile_failed(&mut self.state.writes, &key, format!("{err:#}"));
                    return Ok(());
                }
                if !self.state.writes.contains_key(&key) {
                    // The passive receipt check already distinguished our decision from a conflict.
                    let _ = self.refresh_tickets_read_only(&client).await;
                    return Ok(());
                }
                let result = self
                    .state
                    .bot_threads
                    .get(&req.bot_id)
                    .map(|t| reconcile_bot_decide_match(req, t))
                    .unwrap_or(BotDecideReconcile::ProposalMissing);
                match result {
                    BotDecideReconcile::Applied => {
                        finish_write_ok(&mut self.state.writes, &key);
                        let _ = self.events.send(Event::BotProposalDecided {
                            bot_id: req.bot_id.clone(),
                            proposal_id: req.proposal_id.clone(),
                            call_ref: req.call_ref.clone(),
                        });
                        let _ = self.refresh_tickets_read_only(&client).await;
                        let _ = self.events.send(Event::Notice {
                            text: "已核对确认：工单提案操作已生效。".into(),
                            error: false,
                        });
                    }
                    BotDecideReconcile::Conflict => {
                        finish_write_ok(&mut self.state.writes, &key);
                        let _ = self.events.send(Event::Notice {
                            text: "这张草稿已由其他请求处理，请查看最新工单状态。".into(),
                            error: true,
                        });
                    }
                    BotDecideReconcile::StillDispatching => {
                        finish_reconcile_not_found(
                            &mut self.state.writes,
                            &key,
                            connected_node.as_deref(),
                            Some(
                                "提案已记录决定，但工单仍在等待目标节点确认；可在原受理节点使用原参数重试检查并继续派发。"
                                    .into(),
                            ),
                        );
                    }
                    BotDecideReconcile::PendingOnNode => {
                        finish_reconcile_not_found(
                            &mut self.state.writes,
                            &key,
                            connected_node.as_deref(),
                            None,
                        );
                    }
                    BotDecideReconcile::ProposalMissing => {
                        finish_reconcile_failed(
                            &mut self.state.writes,
                            &key,
                            "未在已加载的对话页中定位到该提案，无法确认状态。".into(),
                        );
                    }
                }
            }
            FrozenWritePayload::TicketCreate(req) | FrozenWritePayload::TicketRetry { req, .. } => {
                let (Some(target), Some(reference)) = (&req.target_node, &req.call_ref) else {
                    finish_reconcile_failed(
                        &mut self.state.writes,
                        &key,
                        "缺少原执行设备或请求编号。".into(),
                    );
                    return Ok(());
                };
                match client.ticket_receipt(target, reference).await {
                    Ok(Some(ticket)) => {
                        finish_write_ok(&mut self.state.writes, &key);
                        self.sync_grace
                            .expect_ticket(&ticket.ticket_id, Instant::now());
                        self.syncing_ticket_logs = None;
                        self.state.syncing_ticket = None;
                        let _ = self.select_ticket(&client, ticket.ticket_id.clone()).await;
                        let event = if let FrozenWritePayload::TicketRetry {
                            source_ticket_id,
                            ..
                        } = &frozen.payload
                        {
                            Event::TicketRetried {
                                source_ticket_id: source_ticket_id.clone(),
                                new_ticket_id: ticket.ticket_id.clone(),
                                call_ref: reference.clone(),
                            }
                        } else {
                            Event::TicketCreated {
                                ticket_id: ticket.ticket_id.clone(),
                                call_ref: reference.clone(),
                            }
                        };
                        let _ = self.events.send(event);
                        let _ = self.events.send(Event::Notice {
                            text: format!("工单 {} 已创建。", ticket.ticket_id),
                            error: false,
                        });
                        let _ = self.refresh_tickets_read_only(&client).await;
                    }
                    Ok(None) => {
                        finish_reconcile_not_found(
                            &mut self.state.writes,
                            &key,
                            connected_node.as_deref(),
                            None,
                        );
                    }
                    Err(err) => {
                        finish_reconcile_failed(&mut self.state.writes, &key, format!("{err:#}"));
                    }
                }
            }
            FrozenWritePayload::TicketCancel { ticket_id, .. } => {
                match client.ticket_get(ticket_id).await {
                    Ok(detail) => {
                        let terminal = detail.state.is_terminal();
                        self.state
                            .ticket_details
                            .insert(detail.ticket_id.clone(), detail.clone());
                        if self
                            .state
                            .selected_ticket
                            .as_ref()
                            .is_some_and(|t| t.ticket_id == detail.ticket_id)
                        {
                            self.state.selected_ticket = Some(detail);
                        }
                        if terminal {
                            finish_write_ok(&mut self.state.writes, &key);
                            let _ = self.refresh_tickets_read_only(&client).await;
                            let _ = self.events.send(Event::Notice {
                                text: "已核对确认：工单已结束或取消。".into(),
                                error: false,
                            });
                        } else {
                            finish_reconcile_not_found(
                                &mut self.state.writes,
                                &key,
                                connected_node.as_deref(),
                                None,
                            );
                        }
                    }
                    Err(err) => {
                        finish_reconcile_failed(&mut self.state.writes, &key, format!("{err:#}"));
                    }
                }
            }
        }
        Ok(())
    }

    async fn handle(&mut self, cmd: Command) -> Result<()> {
        match cmd {
            Command::Refresh => {
                self.state.refreshing = true;
                self.state.bots_loading = true;
                self.state.tickets_loading = true;
                self.publish();
                let res: Result<()> = async {
                    let was_open = self
                        .client
                        .as_ref()
                        .is_some_and(|c| c.connection().is_open());
                    let client = self.ensure_client().await?;
                    if was_open {
                        self.refresh_governance().await;
                    }
                    self.state.nodes = client.nodes().await?;
                    if let Err(err) = self.refresh_bots_read_only(&client).await {
                        self.state.bots_error = Some(format!("{err:#}"));
                    }
                    if let Some(bot_id) = self.state.selected_bot_id.clone()
                        && let Err(err) = self
                            .fetch_bot_thread_read_only(
                                &client,
                                &bot_id,
                                None,
                                Some(DEFAULT_THREAD_LIMIT),
                                OlderRefreshTargets::for_explicit_refresh(),
                            )
                            .await
                    {
                        self.state
                            .bot_thread_error
                            .insert(bot_id, format!("{err:#}"));
                    }
                    self.refresh_tickets_read_only(&client).await?;
                    self.refresh_selected_ticket(&client).await;
                    self.state.last_error = None;
                    Ok(())
                }
                .await;
                self.state.refreshing = false;
                self.state.bots_loading = false;
                self.state.tickets_loading = false;
                res?;
            }
            Command::RefreshBots => {
                self.state.bots_loading = true;
                self.publish();
                let client = match self.ensure_client().await {
                    Ok(c) => c,
                    Err(err) => {
                        self.state.bots_loading = false;
                        self.state.bots_error = Some(format!("{err:#}"));
                        return Err(err);
                    }
                };
                let result = self.refresh_bots_read_only(&client).await;
                self.state.bots_loading = false;
                if let Err(err) = result {
                    self.state.bots_error = Some(format!("{err:#}"));
                    return Err(err);
                }
                if let Some(bot_id) = self.state.selected_bot_id.clone() {
                    let _ = self
                        .fetch_bot_thread_read_only(
                            &client,
                            &bot_id,
                            None,
                            Some(DEFAULT_THREAD_LIMIT),
                            OlderRefreshTargets::for_explicit_refresh(),
                        )
                        .await;
                }
            }
            Command::SelectBot(bot_id) => {
                self.state.selected_bot_id = Some(bot_id.clone());
                self.state.bot_thread_loading.insert(bot_id.clone(), true);
                self.publish();
                let client = match self.ensure_client().await {
                    Ok(c) => c,
                    Err(err) => {
                        self.state.bot_thread_loading.remove(&bot_id);
                        return Err(err);
                    }
                };
                let res = self
                    .fetch_bot_thread_read_only(
                        &client,
                        &bot_id,
                        None,
                        Some(DEFAULT_THREAD_LIMIT),
                        OlderRefreshTargets::for_explicit_refresh(),
                    )
                    .await;
                self.state.bot_thread_loading.remove(&bot_id);
                if let Err(err) = res {
                    self.state
                        .bot_thread_error
                        .insert(bot_id, format!("{err:#}"));
                    return Err(err);
                }
            }
            Command::LoadBotThread {
                bot_id,
                before,
                limit,
            } => {
                self.state.bot_thread_loading.insert(bot_id.clone(), true);
                self.publish();
                let client = match self.ensure_client().await {
                    Ok(c) => c,
                    Err(err) => {
                        self.state.bot_thread_loading.remove(&bot_id);
                        return Err(err);
                    }
                };
                let res = self
                    .fetch_bot_thread_read_only(
                        &client,
                        &bot_id,
                        before.as_deref(),
                        limit.or(Some(DEFAULT_THREAD_LIMIT)),
                        OlderRefreshTargets::for_explicit_refresh(),
                    )
                    .await;
                self.state.bot_thread_loading.remove(&bot_id);
                if let Err(err) = res {
                    self.state
                        .bot_thread_error
                        .insert(bot_id, format!("{err:#}"));
                    return Err(err);
                }
            }
            Command::SubmitWrite {
                payload,
                network_generation,
            } => {
                let client = self.ensure_client().await?;
                ensure!(
                    self.state.network_generation == network_generation,
                    "个人网络已切换，已取消旧网络的写入请求。"
                );
                if let FrozenWritePayload::BotSend(req) = &payload
                    && self
                        .state
                        .bot_direct
                        .get(&req.bot_id)
                        .is_some_and(|d| !d.pending_turns.is_empty())
                {
                    self.sync_bot_direct_turns(&client, &req.bot_id).await;
                    ensure!(
                        self.state
                            .bot_direct
                            .get(&req.bot_id)
                            .is_none_or(|d| d.pending_turns.is_empty()),
                        "当前仍有未导入节点的本机直连对话，请先完成同步后再通过节点发送。"
                    );
                }
                let accepting_node_id = self
                    .state
                    .connected_node_id
                    .clone()
                    .context("缺少当前连接节点 ID，无法提交写入。")?;
                let frozen = begin_new_write(
                    &mut self.state.writes,
                    payload,
                    accepting_node_id,
                    self.state.network_generation,
                )
                .map_err(anyhow::Error::msg)?;
                self.publish();
                self.execute_frozen_write(&client, frozen).await?;
            }
            Command::ReconcileWrite(key) => {
                self.reconcile_write(key).await?;
            }
            Command::RetryWrite(key) => {
                let client = self.ensure_client().await?;
                let frozen = begin_manual_retry(
                    &mut self.state.writes,
                    &key,
                    self.state.connected_node_id.as_deref(),
                    self.state.network_generation,
                )
                .map_err(anyhow::Error::msg)?;
                self.publish();
                self.execute_frozen_write(&client, frozen).await?;
            }
            Command::DiscardWrite(key) => {
                discard_write_if_allowed(&mut self.state.writes, &key)
                    .map_err(anyhow::Error::msg)?;
                let _ = self.events.send(Event::WriteDiscarded(key));
            }
            Command::SetTicketFilter(filter) => {
                self.state.ticket_filter = filter;
                if let Some(client) = self.client.clone() {
                    self.refresh_tickets_read_only(&client).await?;
                }
            }
            Command::SelectTicket(ticket_id) => {
                let client = self.ensure_client().await?;
                self.syncing_ticket_logs = None;
                self.select_ticket(&client, ticket_id).await?;
            }
            Command::LoadTicketLogs { ticket_id, tail } => {
                if self.state.syncing_ticket.as_ref() == Some(&ticket_id) {
                    self.syncing_ticket_logs = Some(tail);
                    return Ok(());
                }
                self.state.ticket_logs_loading = true;
                self.publish();
                let result = async {
                    let client = self.ensure_client().await?;
                    client
                        .ticket_logs(&ticket_id, None, Some(65536), tail)
                        .await
                }
                .await;
                self.state.ticket_logs_loading = false;
                let logs = result?;
                self.state.ticket_logs = Some(logs);
            }
            Command::AuthorizeBotDirect {
                network_generation,
                bot_id,
                base_url,
                model,
                api_key,
                mode,
            } => {
                ensure!(
                    self.state.network_generation == network_generation,
                    "网络已变化，请重新选择 Bot。"
                );
                let Some((net, dev)) = self.current_scope() else {
                    anyhow::bail!("尚未加入个人网络，无法为 Bot 授权本机直连。");
                };
                ensure!(
                    self.state.bots.iter().any(|b| b.bot_id == bot_id)
                        || self.state.bot_threads.contains_key(&bot_id),
                    "未找到目标 Bot，无法授权本机直连。"
                );
                let endpoint =
                    validate_https_endpoint(&base_url, &model).map_err(anyhow::Error::msg)?;
                let trimmed_key = api_key.trim();
                ensure!(
                    !trimmed_key.is_empty(),
                    "请填写 API Key（仅存当前内存，不落盘）。"
                );
                let skey = scope_storage_key(&net, &dev);
                let persisted = self
                    .direct_store
                    .scopes
                    .entry(skey)
                    .or_default()
                    .per_bot
                    .entry(bot_id.clone())
                    .or_default();
                let previous = persisted.clone();
                persisted.endpoint = Some(endpoint.clone());
                persisted.mode = mode;
                if let Err(error) = self.save_direct_store() {
                    if let Some(item) = self
                        .direct_store
                        .scopes
                        .get_mut(&scope_storage_key(&net, &dev))
                        .and_then(|scope| scope.per_bot.get_mut(&bot_id))
                    {
                        *item = previous;
                    }
                    return Err(error);
                }
                self.direct_keys.insert(
                    (net.clone(), dev.clone(), bot_id.clone()),
                    Zeroizing::new(trimmed_key.to_owned()),
                );
                let entry = self.state.bot_direct.entry(bot_id).or_default();
                entry.endpoint = Some(endpoint);
                entry.mode = mode;
                entry.key_loaded = true;
                entry.error = None;
                let _ = self.events.send(Event::Notice {
                    text:
                        "已为当前 Bot 授权本机 HTTPS 直连（API Key 仅存当前内存，不落盘不同步）。"
                            .into(),
                    error: false,
                });
            }
            Command::ClearBotDirectKey { bot_id } => {
                if let Some((net, dev)) = self.current_scope() {
                    self.direct_keys
                        .remove(&(net.clone(), dev.clone(), bot_id.clone()));
                    let skey = scope_storage_key(&net, &dev);
                    if let Some(persisted) = self
                        .direct_store
                        .scopes
                        .get_mut(&skey)
                        .and_then(|s| s.per_bot.get_mut(&bot_id))
                    {
                        persisted.mode = DirectFallbackMode::WhenDisconnected;
                        let _ = self.save_direct_store();
                    }
                }
                if let Some(entry) = self.state.bot_direct.get_mut(&bot_id) {
                    entry.key_loaded = false;
                    entry.mode = DirectFallbackMode::WhenDisconnected;
                    entry.error = None;
                }
                let _ = self.events.send(Event::Notice {
                    text: "已清除当前 Bot 的内存 API Key 并停用本机直连。".into(),
                    error: false,
                });
            }
            Command::SetBotDirectMode { bot_id, mode } => {
                if let Some((net, dev)) = self.current_scope() {
                    let skey = scope_storage_key(&net, &dev);
                    let persisted = self
                        .direct_store
                        .scopes
                        .entry(skey)
                        .or_default()
                        .per_bot
                        .entry(bot_id.clone())
                        .or_default();
                    persisted.mode = mode;
                    self.save_direct_store()?;
                }
                let entry = self.state.bot_direct.entry(bot_id).or_default();
                entry.mode = mode;
            }
            Command::SendBotDirectChat {
                network_generation,
                bot_id,
                endpoint,
                content,
            } => {
                ensure!(
                    self.state.network_generation == network_generation,
                    "网络已变化，请重新选择 Bot。"
                );
                ensure!(
                    !self
                        .state
                        .writes
                        .get(&WriteKey::BotSend(bot_id.clone()))
                        .is_some_and(WriteStatus::is_locked),
                    "请先确认上一条消息的发送状态。"
                );
                let Some((net, dev)) = self.current_scope() else {
                    anyhow::bail!("尚未加入个人网络，无法发送本机直连消息。");
                };
                if self
                    .state
                    .bot_direct
                    .get(&bot_id)
                    .is_some_and(|d| d.busy || d.unsaved)
                {
                    return Ok(());
                }
                ensure!(
                    self.state.direct_destination(&bot_id) == Some(&endpoint),
                    "回复服务已变化，请确认后再发送。"
                );
                let api_key = self
                    .direct_keys
                    .get(&(net.clone(), dev.clone(), bot_id.clone()))
                    .cloned()
                    .context("未找到当前 Bot 的内存 API Key，请重新授权。")?;
                let validated_content =
                    validate_direct_text(&content, "消息内容").map_err(anyhow::Error::msg)?;
                let bot = self
                    .state
                    .bot_threads
                    .get(&bot_id)
                    .map(|t| t.bot.clone())
                    .or_else(|| self.state.bots.iter().find(|b| b.bot_id == bot_id).cloned())
                    .context("未找到目标 Bot 资料。")?;
                let existing_messages = self
                    .state
                    .bot_threads
                    .get(&bot_id)
                    .map(|t| t.messages.as_slice())
                    .unwrap_or(&[]);
                let pending_turns = self
                    .state
                    .bot_direct
                    .get(&bot_id)
                    .map(|d| d.pending_turns.as_slice())
                    .unwrap_or(&[]);
                let context = build_direct_context(
                    &bot,
                    existing_messages,
                    pending_turns,
                    &validated_content,
                );

                if let Some(d) = self.state.bot_direct.get_mut(&bot_id) {
                    d.busy = true;
                    d.error = None;
                }
                self.publish();

                let result = call_bot_direct_https(&endpoint, api_key.as_str(), &context).await;
                if let Some(d) = self.state.bot_direct.get_mut(&bot_id) {
                    d.busy = false;
                }

                match result {
                    Ok(reply) => {
                        if self.current_scope().as_ref() != Some(&(net.clone(), dev.clone())) {
                            return Ok(());
                        }
                        let turn = PendingDirectTurn {
                            call_ref: format!("local-{}", uuid::Uuid::new_v4()),
                            content: validated_content,
                            reply,
                            created_at_ms: chrono::Utc::now().timestamp_millis(),
                            issuer_node_id: None,
                        };
                        let skey = scope_storage_key(&net, &dev);
                        {
                            let persisted = self
                                .direct_store
                                .scopes
                                .entry(skey.clone())
                                .or_default()
                                .per_bot
                                .entry(bot_id.clone())
                                .or_default();
                            persisted.pending_turns.push(turn.clone());
                        }
                        let unsaved = self.save_direct_store().is_err();
                        let updated_queue = self
                            .direct_store
                            .scopes
                            .get(&skey)
                            .and_then(|s| s.per_bot.get(&bot_id))
                            .map(|p| p.pending_turns.clone())
                            .unwrap_or_default();
                        if let Some(d) = self.state.bot_direct.get_mut(&bot_id) {
                            d.pending_turns = updated_queue;
                            d.unsaved = unsaved;
                            d.error = None;
                        }
                        let _ = self.events.send(Event::BotDirectTurnCompleted {
                            bot_id: bot_id.clone(),
                        });
                        self.publish();
                        if !unsaved
                            && self.state.connected
                            && let Some(client) = self.client.clone()
                        {
                            self.sync_bot_direct_turns(&client, &bot_id).await;
                        }
                    }
                    Err(err) => {
                        let msg = format!("{err:#}");
                        if let Some(d) = self.state.bot_direct.get_mut(&bot_id) {
                            d.error = Some(msg);
                        }
                        return Err(err);
                    }
                }
            }
            Command::SyncBotDirectTurns { bot_id } => {
                if self
                    .state
                    .bot_direct
                    .get(&bot_id)
                    .is_some_and(|d| d.unsaved)
                {
                    self.save_direct_store()
                        .context("回复尚未保存，请检查本机存储空间。")?;
                    if let Some(d) = self.state.bot_direct.get_mut(&bot_id) {
                        d.unsaved = false;
                    }
                    if !self.state.connected {
                        return Ok(());
                    }
                }
                let client = self.ensure_client().await?;
                self.sync_bot_direct_turns(&client, &bot_id).await;
            }
            Command::NodeSettings { node, action } => {
                use crate::views::node_settings::SettingsAction;
                let client = self.ensure_client().await;
                self.state.node_settings.begin(&node, &action);
                let client = match client {
                    Ok(client) => client,
                    Err(err) => {
                        self.state.node_settings.finish(&action, Err(err));
                        return Ok(());
                    }
                };
                self.publish();
                let target = Some(node.as_str());
                let result = match &action {
                    SettingsAction::Load => client.node_settings(target).await,
                    SettingsAction::SaveRoots(roots) => {
                        client.configure_node(target, roots.clone()).await
                    }
                    SettingsAction::SetProvider { provider, enabled } => {
                        client
                            .configure_provider(vibeface_client::ProviderConfigureRequest {
                                provider: provider.clone(),
                                target_node: Some(node.clone()),
                                execution: Some(*enabled),
                                ..Default::default()
                            })
                            .await
                    }
                    SettingsAction::Probe => client.probe_providers(target, None).await,
                };
                match result {
                    Err(err) if action.is_write() && err.downcast_ref::<Refused>().is_none() => {
                        let current = client.node_settings(target).await.ok();
                        self.state.node_settings.unconfirmed(current);
                    }
                    result => self.state.node_settings.finish(&action, result),
                }
            }
            action @ (Command::CreateInvite
            | Command::RefreshJoins
            | Command::CompareJoin(_)
            | Command::RejectJoin(_)
            | Command::ApproveJoin { .. }) => {
                self.ensure_client().await?;
                let key = self.identity.as_ref().context("请先连接管理设备")?;
                let mut session = key.connect(None).await?;
                match action {
                    Command::CreateInvite => {
                        self.state.last_invite_link = Some(session.invite().await?);
                    }
                    Command::CompareJoin(id) => {
                        session.confirm_join(&id).await?;
                    }
                    Command::RejectJoin(id) => {
                        session.reject_join(&id).await?;
                    }
                    Command::ApproveJoin { id, code, manage } => {
                        ensure!(
                            session.join_code(&id).await?.as_ref() == Some(&code),
                            "安全码已变化，请重新核对。"
                        );
                        session.grant_join(&id, manage).await?;
                        self.state.last_invite_link = None;
                    }
                    _ => {}
                }
                self.state.pending_joins = read_join_reviews(&mut session).await?;
            }
            Command::Govern {
                network_generation,
                command,
            } => self.govern(network_generation, command).await,
        }
        Ok(())
    }
}

async fn read_join_reviews(
    session: &mut vibeface_client::Session<'_>,
) -> Result<Vec<crate::ui::JoinReview>> {
    let mut reviews = Vec::new();
    for req in session.requests().await? {
        let Some("pending" | "confirming") = req["status"].as_str() else {
            continue;
        };
        let id = req["join_id"].as_str().context("缺少请求编号")?.to_owned();
        let pending = req["status"] == "pending";
        let code = if pending {
            None
        } else {
            session.join_code(&id).await.unwrap_or(None)
        };
        reviews.push(crate::ui::JoinReview {
            id,
            code,
            pending,
            name: req["name"].as_str().unwrap_or("新设备").to_owned(),
            is_node: req["kind"] != "client",
        });
    }
    Ok(reviews)
}

async fn recv_push(
    pushes: &mut Option<broadcast::Receiver<Value>>,
) -> Result<Value, broadcast::error::RecvError> {
    match pushes {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

async fn call_bot_direct_https(
    endpoint: &BotDirectEndpoint,
    api_key: &str,
    messages: &[ChatMessage],
) -> Result<String> {
    let endpoint = validate_https_endpoint(&endpoint.api_base_url, &endpoint.api_model)
        .map_err(anyhow::Error::msg)?;
    ensure!(
        !api_key.trim().is_empty(),
        "请先授权本机 HTTPS API Key（仅存当前内存，不落盘）。"
    );
    ensure!(
        !messages.iter().any(|m| m.content.contains(api_key.trim())),
        "消息包含 API Key，请先移除。"
    );
    let url = format!("{}/chat/completions", endpoint.api_base_url);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    // Strictly chat-only: never pass tools, tool_choice, or functions on local direct turns.
    let body = json!({
        "model": endpoint.api_model,
        "messages": messages,
    });
    let resp = client
        .post(&url)
        .bearer_auth(api_key.trim())
        .json(&body)
        .send()
        .await
        .context("本机 HTTPS 直连请求失败")?;
    let status = resp.status();
    let val: Value = resp
        .json()
        .await
        .context("本机 HTTPS 直连返回了无效 JSON")?;
    ensure!(status.is_success(), "本机 HTTPS 直连错误（HTTP {status}）");
    let reply = val["choices"][0]["message"]["content"]
        .as_str()
        .context("本机 HTTPS 直连响应缺少消息正文")?;
    ensure!(
        !reply.contains(api_key.trim()),
        "回复包含 API Key，已停止保存。"
    );
    validate_direct_text(reply, "模型回复").map_err(anyhow::Error::msg)
}

#[cfg(test)]
mod submission_tests {
    use super::*;
    use vibeface_client::TicketCreateRequest;

    #[test]
    fn delayed_backend_allows_one_write_per_operation_until_processed() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut queue = WriteQueue::default();
        let request = |reference: &str| {
            FrozenWritePayload::TicketCreate(TicketCreateRequest {
                target_node: Some("target".into()),
                title: "build".into(),
                prompt: "check".into(),
                cwd: "/project".into(),
                agent: Some("codex".into()),
                model: None,
                effort: None,
                isolation: None,
                call_ref: Some(reference.into()),
            })
        };
        queue.submit(&tx, 1, request("first")).unwrap();
        queue.submit(&tx, 1, request("second")).unwrap();
        let Command::SubmitWrite { payload, .. } = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(payload.call_ref(), Some("first"));
        queue.processed(0, WriteKey::TicketCreate);
        queue.submit(&tx, 1, request("still-pending")).unwrap();
        assert!(rx.try_recv().is_err());
        queue.processed(1, WriteKey::TicketCreate);
        queue.submit(&tx, 1, request("new")).unwrap();
        assert!(rx.try_recv().is_ok());
        drop(rx);
        assert!(queue.submit(&tx, 2, request("never-sent")).is_err());
        assert!(queue.submit(&tx, 2, request("released")).is_err());
    }

    #[test]
    fn direct_fallback_store_isolates_scopes_and_never_stores_credentials() {
        let mut store = DirectFallbackStore::default();
        let key_a = scope_storage_key("net-1", "dev-a");
        let key_b = scope_storage_key("net-1", "dev-b");
        assert_ne!(key_a, key_b);

        let entry = store
            .scopes
            .entry(key_a.clone())
            .or_default()
            .per_bot
            .entry("bot-1".into())
            .or_default();
        entry.endpoint = Some(BotDirectEndpoint {
            api_base_url: "https://api.openai.com/v1".into(),
            api_model: "gpt-4.1-mini".into(),
        });
        entry.pending_turns.push(PendingDirectTurn {
            call_ref: "local-1".into(),
            content: "hi".into(),
            reply: "hello".into(),
            created_at_ms: 100,
            issuer_node_id: Some("node-1".into()),
        });

        let raw = serde_json::to_string(&store).unwrap();
        assert!(!raw.contains("api_key"));
        assert!(!raw.contains("secret"));
        assert!(!store.scopes.contains_key(&key_b));

        let decoded: DirectFallbackStore = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            decoded.scopes[&key_a].per_bot["bot-1"].pending_turns[0]
                .issuer_node_id
                .as_deref(),
            Some("node-1")
        );
    }
}
