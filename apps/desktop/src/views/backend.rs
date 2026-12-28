//! Background worker connecting Vibeface Desktop to the personal network via
//! `vibeface_client::Client` for persistent Bots, Tickets, and Devices, while keeping the
//! local-only private assistant isolated in memory/local profile storage.
use crate::{
    host::DesktopHost,
    ui::{AssistantProviderMode, DesktopState, LocalAssistantConfig, WriteKey},
    views::bots_state::{
        begin_write, finish_write_err, finish_write_ok, merge_bot_list, merge_bot_profile,
        merge_bot_thread, reconcile_proposal_writes, should_poll_active,
    },
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    runtime::Handle,
    sync::{broadcast, mpsc, watch},
    task::JoinHandle,
};
use vibeface_bridge::platform::privatefs;
use vibeface_client::{
    BotCreateRequest, BotDecideRequest, BotProfile, BotSendRequest, BotUpdateRequest, ChatMessage,
    Client, ClientKey, NodeChatRequest, Refused, TicketCreateRequest, TicketState, replay::Vector,
};

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const MAX_CONSECUTIVE_POLLS: u32 = 60;
const DEFAULT_THREAD_LIMIT: usize = 50;

#[derive(Clone, Debug)]
pub enum Command {
    Refresh,
    RefreshBots,
    SelectBot(String),
    LoadBotThread {
        bot_id: String,
        before: Option<String>,
        limit: Option<usize>,
    },
    CreateBot {
        req: BotCreateRequest,
        is_manual_retry: bool,
    },
    UpdateBot {
        req: BotUpdateRequest,
        is_manual_retry: bool,
    },
    SendBotMessage {
        req: BotSendRequest,
        is_manual_retry: bool,
    },
    DecideBotProposal {
        req: BotDecideRequest,
        is_manual_retry: bool,
    },
    ClearWriteState(WriteKey),
    SetTicketFilter(Option<TicketState>),
    SelectTicket(String),
    CreateTicket {
        req: TicketCreateRequest,
        retry_source_ticket_id: Option<String>,
        is_manual_retry: bool,
    },
    CancelTicket {
        ticket_id: String,
        reason: Option<String>,
    },
    LoadTicketLogs {
        ticket_id: String,
        tail: bool,
    },
    SendLocalChat {
        request_id: u64,
        text: String,
    },
    ClearLocalChat,
    SaveAssistantConfig(LocalAssistantConfig),
    LoadNodeSettings(Option<String>),
    ConfigureNodeRoots {
        target_node: Option<String>,
        roots: Vec<PathBuf>,
    },
    ProbeProviders {
        target_node: Option<String>,
        provider: Option<String>,
    },
    CreateInvite,
    RefreshJoins,
    CompareJoin(String),
    RejectJoin(String),
    ApproveJoin {
        id: String,
        code: String,
    },
}

#[derive(Clone, Debug)]
pub enum Event {
    Notice {
        text: String,
        error: bool,
    },
    StateUpdated,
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
    LocalChatAccepted {
        request_id: u64,
    },
}

pub struct Backend {
    host: DesktopHost,
    profile_dir: PathBuf,
    client: Option<Client>,
    identity: Option<ClientKey>,
    pushes: Option<broadcast::Receiver<Value>>,
    state: DesktopState,
    recent_bot_writes: BTreeMap<String, BotProfile>,
    bot_list_seq: u64,
    bot_thread_seq: BTreeMap<String, u64>,
    ticket_list_seq: u64,
    poll_ticks: u32,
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
                recent_bot_writes: BTreeMap::new(),
                bot_list_seq: 0,
                bot_thread_seq: BTreeMap::new(),
                ticket_list_seq: 0,
                poll_ticks: 0,
                events: event_tx,
                snapshots: snap_tx,
            };
            backend.load_local_assistant();
            backend.publish();

            let mut poll_timer = tokio::time::interval(POLL_INTERVAL);
            poll_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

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
                    }
                    push = recv_push(&mut backend.pushes), if has_pushes => {
                        backend.handle_push(push).await;
                        backend.publish();
                    }
                    _ = poll_timer.tick() => {
                        if should_poll_active(&backend.state) && backend.poll_ticks < MAX_CONSECUTIVE_POLLS {
                            backend.poll_ticks += 1;
                            backend.refresh_live_state().await;
                            backend.publish();
                        }
                    }
                }
            }
            let _ = backend.host.shutdown().await;
        });

        (cmd_tx, event_rx, snap_rx, stop_tx, task)
    }

    fn publish(&self) {
        let _ = self.snapshots.send(Arc::new(self.state.clone()));
        let _ = self.events.send(Event::StateUpdated);
    }

    fn assistant_file(&self) -> PathBuf {
        self.profile_dir.join("assistant-chat.json")
    }

    fn load_local_assistant(&mut self) {
        let path = self.assistant_file();
        if let Ok(bytes) = std::fs::read(&path)
            && let Ok(val) = serde_json::from_slice::<Value>(&bytes)
        {
            if let Ok(mut cfg) =
                serde_json::from_value::<LocalAssistantConfig>(val["config"].clone())
            {
                // Model API keys are never persisted or loaded from disk.
                cfg.api_key.clear();
                self.state.assistant_config = cfg;
            }
            if let Ok(msgs) = serde_json::from_value(val["messages"].clone()) {
                self.state.chat_messages = msgs;
            }
        }
    }

    fn save_local_assistant(&self) -> Result<()> {
        let _ = privatefs::create_dir(&self.profile_dir);
        let payload = json!({
            "config": self.state.assistant_config,
            "messages": self.state.chat_messages,
        });
        let bytes = serde_json::to_vec_pretty(&payload)?;
        privatefs::write_atomic(&self.assistant_file(), &bytes)?;
        Ok(())
    }

    fn handle_disconnect(&mut self) {
        self.client = None;
        self.identity = None;
        self.state.last_invite_link = None;
        self.state.pending_joins.clear();
        self.pushes = None;
        self.state.connected = false;
        self.state.status_label = "已断开".into();
        self.state.refreshing = false;
        self.state.bots_loading = false;
        self.state.tickets_loading = false;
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
        let key = ClientKey::open(&key_dir, passphrase.trim_end_matches(['\r', '\n']))
            .context("桌面客户端身份尚未解锁；请先通过配对或 CLI 加入个人网络。")?;
        let endpoint = key.remembered_endpoint()?;
        let next_network_id = key.network_id().map(str::to_owned);
        let next_node_id = Some(endpoint.node_id().to_owned());

        if self.state.network_id.is_some() && self.state.network_id != next_network_id {
            self.state
                .clear_network_scoped(next_network_id.clone(), next_node_id.clone());
            self.recent_bot_writes.clear();
            self.bot_thread_seq.clear();
        } else {
            self.state.network_id = next_network_id;
            self.state.connected_node_id = next_node_id;
        }

        let client = Client::connect_endpoint(&endpoint, &key).await?;
        let _ = client.subscribe(&Vector::default(), None).await;
        self.pushes = Some(client.connection().subscribe());
        self.state.connected = true;
        self.state.status_label = format!(
            "在线 · {}",
            &endpoint.node_id()[..endpoint.node_id().len().min(8)]
        );
        self.identity = Some(key);
        self.client = Some(client.clone());
        Ok(client)
    }

    async fn handle_push(&mut self, push: Result<Value, broadcast::error::RecvError>) {
        match push {
            Ok(payload) => {
                if payload["type"].as_str() == Some("disconnected") {
                    self.handle_disconnect();
                    return;
                }
                self.poll_ticks = 0;
                self.refresh_live_state().await;
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                self.poll_ticks = 0;
                self.refresh_live_state().await;
            }
            Err(broadcast::error::RecvError::Closed) => {
                self.handle_disconnect();
            }
        }
    }

    /// Read-only refresh triggered by pushes or bounded polling. Never starts work or retries writes.
    async fn refresh_live_state(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if !client.connection().is_open() {
            self.handle_disconnect();
            return;
        }
        if (self.state.last_invite_link.is_some() || !self.state.pending_joins.is_empty())
            && let Some(key) = &self.identity
            && let Ok(mut session) = key.connect(None).await
            && let Ok(requests) = read_join_reviews(&mut session).await
        {
            self.state.pending_joins = requests;
        }
        let _ = self.refresh_bots_read_only(&client).await;
        if let Some(bot_id) = self.state.selected_bot_id.clone() {
            let _ = self
                .fetch_bot_thread_read_only(&client, &bot_id, None, Some(DEFAULT_THREAD_LIMIT))
                .await;
        }
        let _ = self.refresh_tickets_read_only(&client).await;
        self.refresh_selected_ticket(&client).await;
    }

    async fn refresh_selected_ticket(&mut self, client: &Client) {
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
        self.state.bots_error = None;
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
    ) -> Result<()> {
        let entry = self.bot_thread_seq.entry(bot_id.to_owned()).or_insert(0);
        *entry = entry.wrapping_add(1);
        let seq = *entry;
        let fetched = client.bot_get(bot_id, before, limit).await?;
        if self.bot_thread_seq.get(bot_id).copied() != Some(seq) {
            return Ok(());
        }
        let merged = merge_bot_thread(
            self.state.bot_threads.get(bot_id),
            fetched,
            before.is_some(),
        );
        reconcile_proposal_writes(&mut self.state.writes, bot_id, &merged);
        merge_bot_profile(&mut self.state.bots, merged.bot.clone());
        self.state.bot_threads.insert(bot_id.to_owned(), merged);
        self.state.bot_thread_error.remove(bot_id);
        Ok(())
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
                    let client = self.ensure_client().await?;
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
                    .fetch_bot_thread_read_only(&client, &bot_id, None, Some(DEFAULT_THREAD_LIMIT))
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
            Command::CreateBot {
                mut req,
                is_manual_retry,
            } => {
                let key = WriteKey::BotCreate;
                let call_ref = match begin_write(
                    &mut self.state.writes,
                    key.clone(),
                    req.call_ref.clone(),
                    is_manual_retry,
                ) {
                    Ok(r) => r,
                    Err(msg) => anyhow::bail!(msg),
                };
                req.call_ref = call_ref.clone();
                self.publish();
                let result = async {
                    let client = self.ensure_client().await?;
                    client.bot_create(req).await
                }
                .await;
                match result {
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
                        if let Some(client) = self.client.clone() {
                            let _ = self
                                .fetch_bot_thread_read_only(
                                    &client,
                                    &bot_id,
                                    None,
                                    Some(DEFAULT_THREAD_LIMIT),
                                )
                                .await;
                        }
                    }
                    Err(err) => {
                        let is_refused = err.downcast_ref::<Refused>().is_some();
                        let message = format!("{err:#}");
                        finish_write_err(
                            &mut self.state.writes,
                            key,
                            call_ref,
                            is_refused,
                            message,
                        );
                        return Err(err);
                    }
                }
            }
            Command::UpdateBot {
                mut req,
                is_manual_retry,
            } => {
                let bot_id = req.bot_id.clone();
                let key = WriteKey::BotUpdate(bot_id.clone());
                let call_ref = match begin_write(
                    &mut self.state.writes,
                    key.clone(),
                    req.call_ref.clone(),
                    is_manual_retry,
                ) {
                    Ok(r) => r,
                    Err(msg) => anyhow::bail!(msg),
                };
                req.call_ref = call_ref.clone();
                self.publish();
                let result = async {
                    let client = self.ensure_client().await?;
                    client.bot_update(req).await
                }
                .await;
                match result {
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
                    }
                    Err(err) => {
                        let is_refused = err.downcast_ref::<Refused>().is_some();
                        let message = format!("{err:#}");
                        finish_write_err(
                            &mut self.state.writes,
                            key,
                            call_ref,
                            is_refused,
                            message,
                        );
                        return Err(err);
                    }
                }
            }
            Command::SendBotMessage {
                mut req,
                is_manual_retry,
            } => {
                let bot_id = req.bot_id.clone();
                let key = WriteKey::BotSend(bot_id.clone());
                let call_ref = match begin_write(
                    &mut self.state.writes,
                    key.clone(),
                    req.call_ref.clone(),
                    is_manual_retry,
                ) {
                    Ok(r) => r,
                    Err(msg) => anyhow::bail!(msg),
                };
                req.call_ref = call_ref.clone();
                self.publish();
                let result = async {
                    let client = self.ensure_client().await?;
                    client.bot_send(req).await
                }
                .await;
                match result {
                    Ok(thread) => {
                        finish_write_ok(&mut self.state.writes, &key);
                        let merged =
                            merge_bot_thread(self.state.bot_threads.get(&bot_id), thread, false);
                        reconcile_proposal_writes(&mut self.state.writes, &bot_id, &merged);
                        self.recent_bot_writes
                            .insert(merged.bot.bot_id.clone(), merged.bot.clone());
                        merge_bot_profile(&mut self.state.bots, merged.bot.clone());
                        self.state.bot_threads.insert(bot_id.clone(), merged);
                        self.state.bot_thread_error.remove(&bot_id);
                        self.poll_ticks = 0;
                        let _ = self
                            .events
                            .send(Event::BotMessageAccepted { bot_id, call_ref });
                    }
                    Err(err) => {
                        let is_refused = err.downcast_ref::<Refused>().is_some();
                        let message = format!("{err:#}");
                        finish_write_err(
                            &mut self.state.writes,
                            key,
                            call_ref.clone(),
                            is_refused,
                            message.clone(),
                        );
                        let _ = self.events.send(Event::BotSendFailed {
                            bot_id,
                            call_ref,
                            refused: is_refused,
                            error: message,
                        });
                        return Err(err);
                    }
                }
            }
            Command::DecideBotProposal {
                mut req,
                is_manual_retry,
            } => {
                let bot_id = req.bot_id.clone();
                let proposal_id = req.proposal_id.clone();
                let key = WriteKey::BotDecide {
                    bot_id: bot_id.clone(),
                    proposal_id: proposal_id.clone(),
                };
                let call_ref = match begin_write(
                    &mut self.state.writes,
                    key.clone(),
                    req.call_ref.clone(),
                    is_manual_retry,
                ) {
                    Ok(r) => r,
                    Err(msg) => anyhow::bail!(msg),
                };
                req.call_ref = call_ref.clone();
                self.publish();
                let result = async {
                    let client = self.ensure_client().await?;
                    client.bot_decide(req).await
                }
                .await;
                match result {
                    Ok(thread) => {
                        finish_write_ok(&mut self.state.writes, &key);
                        let merged =
                            merge_bot_thread(self.state.bot_threads.get(&bot_id), thread, false);
                        reconcile_proposal_writes(&mut self.state.writes, &bot_id, &merged);
                        merge_bot_profile(&mut self.state.bots, merged.bot.clone());
                        self.state.bot_threads.insert(bot_id.clone(), merged);
                        self.poll_ticks = 0;
                        let _ = self.events.send(Event::BotProposalDecided {
                            bot_id,
                            proposal_id,
                            call_ref,
                        });
                        if let Some(client) = self.client.clone() {
                            let _ = self.refresh_tickets_read_only(&client).await;
                        }
                    }
                    Err(err) => {
                        let is_refused = err.downcast_ref::<Refused>().is_some();
                        let message = format!("{err:#}");
                        finish_write_err(
                            &mut self.state.writes,
                            key,
                            call_ref,
                            is_refused,
                            message,
                        );
                        return Err(err);
                    }
                }
            }
            Command::ClearWriteState(key) => {
                self.state.writes.remove(&key);
            }
            Command::SetTicketFilter(filter) => {
                self.state.ticket_filter = filter;
                if let Some(client) = self.client.clone() {
                    self.refresh_tickets_read_only(&client).await?;
                }
            }
            Command::SelectTicket(ticket_id) => {
                let client = self.ensure_client().await?;
                let detail = client.ticket_get(&ticket_id).await?;
                self.state
                    .ticket_details
                    .insert(detail.ticket_id.clone(), detail.clone());
                self.state.selected_ticket = Some(detail);
                self.state.ticket_logs = None;
                let _ = self.events.send(Event::TicketDetailLoaded { ticket_id });
            }
            Command::CreateTicket {
                mut req,
                retry_source_ticket_id,
                is_manual_retry,
            } => {
                let key = retry_source_ticket_id
                    .clone()
                    .map(WriteKey::TicketRetry)
                    .unwrap_or(WriteKey::TicketCreate);
                let initial_ref = req
                    .call_ref
                    .clone()
                    .filter(|r| !r.trim().is_empty())
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                let call_ref = match begin_write(
                    &mut self.state.writes,
                    key.clone(),
                    initial_ref,
                    is_manual_retry,
                ) {
                    Ok(r) => r,
                    Err(msg) => anyhow::bail!(msg),
                };
                req.call_ref = Some(call_ref.clone());
                self.publish();
                let result = async {
                    let client = self.ensure_client().await?;
                    client.ticket_create(req).await
                }
                .await;
                match result {
                    Ok(detail) => {
                        finish_write_ok(&mut self.state.writes, &key);
                        let new_id = detail.ticket_id.clone();
                        self.state
                            .ticket_details
                            .insert(new_id.clone(), detail.clone());
                        self.state.selected_ticket = Some(detail);
                        self.state.ticket_logs = None;
                        if let Some(client) = self.client.clone() {
                            let _ = self.refresh_tickets_read_only(&client).await;
                        }
                        if let Some(source_ticket_id) = retry_source_ticket_id {
                            let _ = self.events.send(Event::TicketRetried {
                                source_ticket_id,
                                new_ticket_id: new_id.clone(),
                                call_ref,
                            });
                            let _ = self.events.send(Event::Notice {
                                text: format!("已创建重试工单 {new_id}"),
                                error: false,
                            });
                        } else {
                            let _ = self.events.send(Event::TicketCreated {
                                ticket_id: new_id.clone(),
                                call_ref,
                            });
                            let _ = self.events.send(Event::Notice {
                                text: format!("已创建工单 {new_id}"),
                                error: false,
                            });
                        }
                    }
                    Err(err) => {
                        let is_refused = err.downcast_ref::<Refused>().is_some();
                        let message = format!("{err:#}");
                        finish_write_err(
                            &mut self.state.writes,
                            key,
                            call_ref,
                            is_refused,
                            message,
                        );
                        return Err(err);
                    }
                }
            }
            Command::CancelTicket { ticket_id, reason } => {
                let key = WriteKey::TicketCancel(ticket_id.clone());
                let call_ref = match begin_write(
                    &mut self.state.writes,
                    key.clone(),
                    uuid::Uuid::new_v4().to_string(),
                    false,
                ) {
                    Ok(r) => r,
                    Err(msg) => anyhow::bail!(msg),
                };
                self.publish();
                let result = async {
                    let client = self.ensure_client().await?;
                    client.ticket_cancel(&ticket_id, reason.as_deref()).await
                }
                .await;
                match result {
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
                        if let Some(client) = self.client.clone() {
                            let _ = self.refresh_tickets_read_only(&client).await;
                            if let Some(bot_id) = self.state.selected_bot_id.clone() {
                                let _ = self
                                    .fetch_bot_thread_read_only(
                                        &client,
                                        &bot_id,
                                        None,
                                        Some(DEFAULT_THREAD_LIMIT),
                                    )
                                    .await;
                            }
                        }
                    }
                    Err(err) => {
                        let is_refused = err.downcast_ref::<Refused>().is_some();
                        let message = format!("{err:#}");
                        finish_write_err(
                            &mut self.state.writes,
                            key,
                            call_ref,
                            is_refused,
                            message,
                        );
                        return Err(err);
                    }
                }
            }
            Command::LoadTicketLogs { ticket_id, tail } => {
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
            Command::SendLocalChat { request_id, text } => {
                let trimmed = text.trim();
                if trimmed.is_empty() || self.state.chat_busy {
                    return Ok(());
                }
                let mut outgoing = self.state.chat_messages.clone();
                outgoing.push(ChatMessage {
                    role: "user".into(),
                    content: trimmed.to_owned(),
                });
                self.state.chat_busy = true;
                self.state.chat_error = None;
                self.publish();
                let cfg = self.state.assistant_config.clone();
                let reply = match cfg.mode {
                    AssistantProviderMode::LocalApiKey => {
                        call_local_openai_compatible(&cfg, &outgoing).await
                    }
                    AssistantProviderMode::NodeAgent => {
                        let client = match self.ensure_client().await {
                            Ok(c) => c,
                            Err(err) => {
                                self.state.chat_busy = false;
                                self.state.chat_error = Some(format!("{err:#}"));
                                return Err(err);
                            }
                        };
                        client
                            .node_chat(NodeChatRequest {
                                target_node: cfg.node_target.clone(),
                                agent: cfg.node_agent.clone(),
                                model: cfg.node_model.clone(),
                                cwd: None,
                                system_prompt: None,
                                include_recent_tickets: cfg.include_recent_tickets,
                                messages: outgoing.clone(),
                            })
                            .await
                            .map(|r| r.text)
                    }
                };
                self.state.chat_busy = false;
                match reply {
                    Ok(content) => {
                        outgoing.push(ChatMessage {
                            role: "assistant".into(),
                            content,
                        });
                        self.state.chat_messages = outgoing;
                        self.state.chat_error = None;
                        let _ = self.save_local_assistant();
                        let _ = self.events.send(Event::LocalChatAccepted { request_id });
                    }
                    Err(err) => {
                        self.state.chat_error = Some(format!("{err:#}"));
                        return Err(err);
                    }
                }
            }
            Command::ClearLocalChat => {
                self.state.chat_messages.clear();
                self.state.chat_error = None;
                self.save_local_assistant()?;
            }
            Command::SaveAssistantConfig(cfg) => {
                self.state.assistant_config = cfg;
                self.save_local_assistant()?;
                let _ = self.events.send(Event::Notice {
                    text: "本机私密助手配置已更新（API Key 仅保存在当前内存，不会写入磁盘）。"
                        .into(),
                    error: false,
                });
            }
            Command::LoadNodeSettings(target) => {
                let client = self.ensure_client().await?;
                let key = target.clone().unwrap_or_else(|| "local".into());
                let settings = client.node_settings(target.as_deref()).await?;
                self.state
                    .node_settings_json
                    .insert(key, serde_json::to_string_pretty(&settings)?);
            }
            Command::ConfigureNodeRoots { target_node, roots } => {
                let client = self.ensure_client().await?;
                let key = target_node.clone().unwrap_or_else(|| "local".into());
                let settings = client.configure_node(target_node.as_deref(), roots).await?;
                self.state
                    .node_settings_json
                    .insert(key, serde_json::to_string_pretty(&settings)?);
                let _ = self.events.send(Event::Notice {
                    text: "节点允许目录已更新。".into(),
                    error: false,
                });
            }
            Command::ProbeProviders {
                target_node,
                provider,
            } => {
                let client = self.ensure_client().await?;
                let key = target_node.clone().unwrap_or_else(|| "local".into());
                let res = client
                    .probe_providers(target_node.as_deref(), provider.as_deref())
                    .await?;
                self.state
                    .probe_results_json
                    .insert(key, serde_json::to_string_pretty(&res)?);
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
                    Command::ApproveJoin { id, code } => {
                        ensure!(
                            session.join_code(&id).await?.as_ref() == Some(&code),
                            "安全码已变化，请重新核对。"
                        );
                        session.grant_join(&id, false).await?;
                        self.state.last_invite_link = None;
                    }
                    _ => {}
                }
                self.state.pending_joins = read_join_reviews(&mut session).await?;
            }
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
            is_node: req["kind"] == "node",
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

async fn call_local_openai_compatible(
    cfg: &LocalAssistantConfig,
    messages: &[ChatMessage],
) -> Result<String> {
    ensure!(
        !cfg.api_key.trim().is_empty(),
        "请先填写本机 API Key（仅存当前内存，不落盘）。"
    );
    let url = format!(
        "{}/chat/completions",
        cfg.api_base_url.trim_end_matches('/')
    );
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()?;
    let body = json!({
        "model": cfg.api_model,
        "messages": messages,
    });
    let resp = client
        .post(&url)
        .bearer_auth(cfg.api_key.trim())
        .json(&body)
        .send()
        .await
        .context("本机直连 API 请求失败")?;
    let status = resp.status();
    let val: Value = resp.json().await.context("本机直连 API 返回了无效 JSON")?;
    ensure!(status.is_success(), "本机直连 API 错误（HTTP {status}）");
    val["choices"][0]["message"]["content"]
        .as_str()
        .map(str::to_owned)
        .context("本机直连 API 响应缺少消息正文")
}
