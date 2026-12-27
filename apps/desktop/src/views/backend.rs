//! Thin background worker connecting Vibeface Desktop to the personal network via
//! `vibeface_client::Client` and managing local-only assistant chat history.
use crate::{
    host::DesktopHost,
    ui::{AssistantProviderMode, DesktopState, LocalAssistantConfig},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{
    runtime::Handle,
    sync::{mpsc, watch},
    task::JoinHandle,
};
use vibeface_bridge::platform::privatefs;
use vibeface_client::{
    ChatMessage, Client, ClientKey, NodeChatRequest, TicketCreateRequest, TicketState,
};

#[derive(Clone, Debug)]
pub enum Command {
    Refresh,
    SetTicketFilter(Option<TicketState>),
    SelectTicket(String),
    CreateTicket(TicketCreateRequest),
    CancelTicket {
        ticket_id: String,
        reason: Option<String>,
    },
    LoadTicketLogs {
        ticket_id: String,
        tail: bool,
    },
    SendChat(String),
    ClearChat,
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
    ApproveJoin(Value),
}

#[derive(Clone, Debug)]
pub enum Event {
    Notice { text: String, error: bool },
    StateUpdated,
}

pub struct Backend {
    host: DesktopHost,
    profile_dir: PathBuf,
    client: Option<Client>,
    state: DesktopState,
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
            status_label: "Disconnected".into(),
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
                state: initial,
                events: event_tx,
                snapshots: snap_tx,
            };
            backend.load_local_assistant();
            backend.publish();

            loop {
                tokio::select! {
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                    }
                    Some(cmd) = cmd_rx.recv() => {
                        if let Err(err) = backend.handle(cmd).await {
                            let _ = backend.events.send(Event::Notice {
                                text: format!("{err:#}"),
                                error: true,
                            });
                        }
                        backend.publish();
                    }
                    else => break,
                }
            }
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
            if let Ok(cfg) = serde_json::from_value(val["config"].clone()) {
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

    async fn ensure_client(&mut self) -> Result<&Client> {
        if self.client.is_none() {
            let key_dir = self.profile_dir.join("client");
            let passphrase = std::env::var("VIBEFACE_CLIENT_PASSPHRASE").unwrap_or_default();
            let key = ClientKey::open(&key_dir, &passphrase).context(
                "desktop client identity not unlocked; pair this device via vibeface CLI",
            )?;
            let endpoint = key.remembered_endpoint()?;
            let client = Client::connect_endpoint(&endpoint, &key).await?;
            self.state.connected = true;
            self.state.status_label = format!("Connected ({})", endpoint.node_id());
            self.client = Some(client);
        }
        Ok(self.client.as_ref().expect("client initialized"))
    }

    async fn handle(&mut self, cmd: Command) -> Result<()> {
        let _ = &self.host;
        match cmd {
            Command::Refresh => {
                let client = self.ensure_client().await?.clone();
                let nodes = client.nodes().await?;
                let tickets = client
                    .ticket_list(self.state.ticket_filter, None, Some(100))
                    .await?;
                self.state.nodes = nodes;
                self.state.tickets = tickets;
                self.state.status_label = "Online".into();
            }
            Command::SetTicketFilter(filter) => {
                self.state.ticket_filter = filter;
                if let Some(client) = self.client.clone() {
                    self.state.tickets = client.ticket_list(filter, None, Some(100)).await?;
                }
            }
            Command::SelectTicket(ticket_id) => {
                let client = self.ensure_client().await?.clone();
                let detail = client.ticket_get(&ticket_id).await?;
                self.state.selected_ticket = Some(detail);
                self.state.ticket_logs = None;
            }
            Command::CreateTicket(req) => {
                let client = self.ensure_client().await?.clone();
                let detail = client.ticket_create(req).await?;
                self.state.selected_ticket = Some(detail.clone());
                self.state.tickets = client
                    .ticket_list(self.state.ticket_filter, None, Some(100))
                    .await?;
                let _ = self.events.send(Event::Notice {
                    text: format!("Created ticket {}", detail.ticket_id),
                    error: false,
                });
            }
            Command::CancelTicket { ticket_id, reason } => {
                let client = self.ensure_client().await?.clone();
                let detail = client.ticket_cancel(&ticket_id, reason.as_deref()).await?;
                self.state.selected_ticket = Some(detail);
                self.state.tickets = client
                    .ticket_list(self.state.ticket_filter, None, Some(100))
                    .await?;
            }
            Command::LoadTicketLogs { ticket_id, tail } => {
                let client = self.ensure_client().await?.clone();
                let logs = client
                    .ticket_logs(&ticket_id, None, Some(65536), tail)
                    .await?;
                self.state.ticket_logs = Some(logs);
            }
            Command::SendChat(text) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    return Ok(());
                }
                self.state.chat_messages.push(ChatMessage {
                    role: "user".into(),
                    content: trimmed.to_owned(),
                });
                self.state.chat_busy = true;
                self.publish();
                let cfg = self.state.assistant_config.clone();
                let reply = match cfg.mode {
                    AssistantProviderMode::LocalApiKey => {
                        call_local_openai_compatible(&cfg, &self.state.chat_messages).await
                    }
                    AssistantProviderMode::NodeAgent => {
                        let client = self.ensure_client().await?.clone();
                        client
                            .node_chat(NodeChatRequest {
                                target_node: cfg.node_target.clone(),
                                agent: cfg.node_agent.clone(),
                                model: cfg.node_model.clone(),
                                cwd: None,
                                system_prompt: None,
                                include_recent_tickets: cfg.include_recent_tickets,
                                messages: self.state.chat_messages.clone(),
                            })
                            .await
                            .map(|r| r.text)
                    }
                };
                self.state.chat_busy = false;
                match reply {
                    Ok(content) => {
                        self.state.chat_messages.push(ChatMessage {
                            role: "assistant".into(),
                            content,
                        });
                        let _ = self.save_local_assistant();
                    }
                    Err(err) => {
                        let _ = self.save_local_assistant();
                        return Err(err);
                    }
                }
            }
            Command::ClearChat => {
                self.state.chat_messages.clear();
                self.save_local_assistant()?;
            }
            Command::SaveAssistantConfig(cfg) => {
                self.state.assistant_config = cfg;
                self.save_local_assistant()?;
            }
            Command::LoadNodeSettings(target) => {
                let client = self.ensure_client().await?.clone();
                let key = target.clone().unwrap_or_else(|| "local".into());
                let settings = client.node_settings(target.as_deref()).await?;
                self.state
                    .node_settings_json
                    .insert(key, serde_json::to_string_pretty(&settings)?);
            }
            Command::ConfigureNodeRoots { target_node, roots } => {
                let client = self.ensure_client().await?.clone();
                let key = target_node.clone().unwrap_or_else(|| "local".into());
                let settings = client.configure_node(target_node.as_deref(), roots).await?;
                self.state
                    .node_settings_json
                    .insert(key, serde_json::to_string_pretty(&settings)?);
            }
            Command::ProbeProviders {
                target_node,
                provider,
            } => {
                let client = self.ensure_client().await?.clone();
                let key = target_node.clone().unwrap_or_else(|| "local".into());
                let res = client
                    .probe_providers(target_node.as_deref(), provider.as_deref())
                    .await?;
                self.state
                    .probe_results_json
                    .insert(key, serde_json::to_string_pretty(&res)?);
            }
            Command::CreateInvite => {
                let client = self.ensure_client().await?.clone();
                let invite = client.node_invite().await?;
                self.state.last_invite_link = invite["link"].as_str().map(str::to_owned);
            }
            Command::RefreshJoins => {
                let client = self.ensure_client().await?.clone();
                let joins = client.pending_joins().await?;
                self.state.pending_joins_json = serde_json::to_string_pretty(&joins)?;
            }
            Command::ApproveJoin(params) => {
                let client = self.ensure_client().await?.clone();
                let _ = client.approve_join(params).await?;
                let joins = client.pending_joins().await?;
                self.state.pending_joins_json = serde_json::to_string_pretty(&joins)?;
            }
        }
        Ok(())
    }
}

async fn call_local_openai_compatible(
    cfg: &LocalAssistantConfig,
    messages: &[ChatMessage],
) -> Result<String> {
    ensure!(!cfg.api_key.trim().is_empty(), "local API key is empty");
    let url = format!(
        "{}/chat/completions",
        cfg.api_base_url.trim_end_matches('/')
    );
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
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
        .context("local API request failed")?;
    let status = resp.status();
    let val: Value = resp
        .json()
        .await
        .context("invalid local API JSON response")?;
    ensure!(status.is_success(), "local API error (HTTP {status})");
    val["choices"][0]["message"]["content"]
        .as_str()
        .map(str::to_owned)
        .context("local API response missing message content")
}

#[allow(dead_code)]
fn _profile_path_used(_p: &Path) {}
