//! Personal Node runtime: identity, membership, linear ticket engine, remote control,
//! outbound gateway attach, and peer sync.
use crate::clock::now_ms;
use crate::command::{BusinessInput, BusinessMethodError, BusinessRejection};
pub(crate) use crate::store::actor::{ClientAuthorityState, ClientMembership};
use crate::{
    config::{self, Config},
    crypto::LocalIdentity,
    identity::{AuthorizationView, IdentityKind, NetworkState},
    maintenance::Gate,
    model::*,
    providers::Provider,
    store::StoreActor,
};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, broadcast, mpsc, watch};

mod bots;
#[allow(dead_code)]
mod child_pipes;
pub(crate) mod health;
pub(crate) mod mcp_auth;
#[allow(dead_code)]
mod peers;
mod projects;
#[allow(dead_code)]
mod provider_adapter;
#[allow(dead_code)]
mod provider_probe;
#[allow(dead_code)]
mod relay;
mod settings;
pub mod ticket_runner;
pub mod tickets;

pub use settings::NodeSettings;

#[derive(Clone, Debug)]
pub enum UserScope {
    Network,
}

#[derive(Clone, Debug)]
pub enum Access {
    User {
        network_id: String,
        scope: UserScope,
        device_id: String,
        can_manage_node: bool,
        local_cookie: Option<String>,
    },
}

impl Access {
    pub fn network_id(&self) -> &str {
        match self {
            Self::User { network_id, .. } => network_id,
        }
    }

    pub fn device_id(&self) -> &str {
        match self {
            Self::User { device_id, .. } => device_id,
        }
    }

    pub fn can_manage_node(&self) -> bool {
        match self {
            Self::User {
                can_manage_node, ..
            } => *can_manage_node,
        }
    }

    pub fn local_cookie(&self) -> Option<&str> {
        match self {
            Self::User { local_cookie, .. } => local_cookie.as_deref(),
        }
    }

    pub fn is_user(&self) -> bool {
        true
    }
}

#[derive(Clone)]
pub struct Update {
    pub network_id: String,
    pub payload: Value,
}

pub(crate) struct Notices {
    boot: String,
    counts: std::sync::Mutex<HashMap<String, u64>>,
}

impl Default for Notices {
    fn default() -> Self {
        Self {
            boot: uuid::Uuid::new_v4().to_string(),
            counts: Default::default(),
        }
    }
}

impl Notices {
    pub(crate) fn current(&self, network: &str) -> Value {
        let n = self
            .counts
            .lock()
            .expect("notices")
            .get(network)
            .copied()
            .unwrap_or(0);
        json!({"boot": self.boot, "n": n})
    }

    fn next(&self, network: &str) -> Value {
        let mut counts = self.counts.lock().expect("notices");
        let n = counts.entry(network.to_owned()).or_default();
        *n += 1;
        json!({"boot": self.boot, "n": *n})
    }
}

type BackgroundFuture = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

const BACKGROUND_QUEUE_CAPACITY: usize = 256;
const BACKGROUND_MAX_TASKS: usize = 512;
const LOOP_INITIAL_BACKOFF: Duration = Duration::from_secs(1);
const LOOP_MAX_BACKOFF: Duration = Duration::from_secs(30);
const LOOP_HEALTHY_RESET: Duration = Duration::from_secs(60);
const LOOP_CRASH_WINDOW: Duration = Duration::from_secs(120);
const LOOP_CRASH_LIMIT: usize = 10;

/// Runs a long-lived daemon loop with panic recovery and exponential backoff.
/// If the loop crash-loops repeatedly inside `LOOP_CRASH_WINDOW`, escalates to a process restart.
async fn supervise_loop<F, Fut>(name: &'static str, mut factory: F)
where
    F: FnMut() -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    use futures_util::FutureExt as _;
    use std::collections::VecDeque;

    let mut backoff = LOOP_INITIAL_BACKOFF;
    let mut recent_failures: VecDeque<Instant> = VecDeque::with_capacity(LOOP_CRASH_LIMIT);

    loop {
        let started = Instant::now();
        let outcome = std::panic::AssertUnwindSafe(factory()).catch_unwind().await;
        let ran_for = started.elapsed();
        let reason = match outcome {
            Ok(()) => "exited unexpectedly".to_owned(),
            Err(payload) => payload
                .downcast_ref::<&str>()
                .map(|s| format!("panic: {s}"))
                .or_else(|| {
                    payload
                        .downcast_ref::<String>()
                        .map(|s| format!("panic: {s}"))
                })
                .unwrap_or_else(|| "panic without message".to_owned()),
        };

        if ran_for >= LOOP_HEALTHY_RESET {
            backoff = LOOP_INITIAL_BACKOFF;
            recent_failures.clear();
        }
        let now = Instant::now();
        while let Some(&oldest) = recent_failures.front() {
            if now.saturating_duration_since(oldest) > LOOP_CRASH_WINDOW {
                recent_failures.pop_front();
            } else {
                break;
            }
        }
        recent_failures.push_back(now);

        if recent_failures.len() >= LOOP_CRASH_LIMIT {
            crate::memory_guard::trigger_process_restart(
                "runtime.loop_crash_loop",
                &format!(
                    "critical loop '{name}' failed {LOOP_CRASH_LIMIT} times in {}s ({reason})",
                    LOOP_CRASH_WINDOW.as_secs()
                ),
            );
            return;
        }

        tracing::error!(
            event = "runtime.loop_restarting",
            loop_name = name,
            reason = %reason,
            recent_failures = recent_failures.len(),
            backoff_ms = backoff.as_millis() as u64,
            "critical background loop failed; restarting after backoff"
        );
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(LOOP_MAX_BACKOFF);
    }
}

struct BackgroundTasks {
    commands: std::sync::Mutex<Option<mpsc::Sender<BackgroundFuture>>>,
    stop: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    supervisor: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl BackgroundTasks {
    fn new() -> Self {
        let (sender, mut receiver) = mpsc::channel::<BackgroundFuture>(BACKGROUND_QUEUE_CAPACITY);
        let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
        let supervisor = tokio::spawn(async move {
            let mut tasks = tokio::task::JoinSet::new();
            let mut stopping = false;
            loop {
                if stopping && tasks.is_empty() {
                    break;
                }
                tokio::select! {
                    biased;
                    _ = &mut stop_rx, if !stopping => {
                        stopping = true;
                        tasks.abort_all();
                    }
                    result = tasks.join_next(), if !tasks.is_empty() => {
                        if let Some(Err(error)) = result && !error.is_cancelled() {
                            tracing::warn!(event = "runtime.background_task", %error, "background task failed");
                        }
                    }
                    command = receiver.recv(), if !stopping && tasks.len() < BACKGROUND_MAX_TASKS => match command {
                        Some(task) => { tasks.spawn(task); }
                        None => {
                            stopping = true;
                            tasks.abort_all();
                        }
                    },
                }
            }
        });
        Self {
            commands: std::sync::Mutex::new(Some(sender)),
            stop: std::sync::Mutex::new(Some(stop_tx)),
            supervisor: Mutex::new(Some(supervisor)),
        }
    }

    fn spawn(&self, future: impl Future<Output = ()> + Send + 'static) -> Result<()> {
        let commands = self
            .commands
            .lock()
            .map_err(|_| anyhow::anyhow!("background task sender lock poisoned"))?;
        let sender = commands
            .as_ref()
            .context("Node background tasks are shutting down")?;
        sender
            .try_send(Box::pin(future))
            .map_err(|_| anyhow::anyhow!("Node background task queue unavailable"))
    }

    async fn shutdown(&self) {
        let _ = self
            .commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(stop) = self
            .stop
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = stop.send(());
        }
        if let Some(supervisor) = self.supervisor.lock().await.take() {
            let _ = supervisor.await;
        }
    }
}

pub struct Runtime {
    pub config: Config,
    pub delivery: crate::delivery::Delivery,
    pub(crate) data_dir: PathBuf,
    settings: std::sync::Mutex<NodeSettings>,
    providers: Arc<std::sync::Mutex<crate::providers::Local>>,
    pub(crate) host: crate::discovery::Host,
    provider_probes: std::sync::Mutex<BTreeMap<Provider, provider_probe::CachedProviderProbe>>,
    claude_auth_cache: std::sync::Mutex<Option<provider_probe::CachedClaudeLogin>>,
    claude_auth_cache_gen: std::sync::atomic::AtomicU64,
    provider_probe_locks: BTreeMap<Provider, Mutex<()>>,
    #[allow(dead_code)]
    pub(crate) pending_provider_launches: std::sync::atomic::AtomicBool,
    pub(crate) config_save: Mutex<()>,
    pub identity: LocalIdentity,
    pub store: StoreActor,
    net: std::sync::OnceLock<Arc<crate::net::Net>>,
    router: Mutex<Option<iroh::protocol::Router>>,
    relay: Mutex<Option<crate::net::RelayServer>>,
    volunteer: relay::Volunteer,
    pub(crate) notices: Notices,
    background_tasks: BackgroundTasks,
    sync_peers: std::sync::Mutex<HashMap<String, peers::PeerSync>>,
    removed_sync_limits: peers::RemovedSyncLimits,
    pub(crate) mcp_forward_limits: peers::McpForwardLimits,
    pub(crate) gateway_hub: Arc<crate::net::gateway::GatewayHub>,
    pub(crate) gateway_client: Arc<crate::net::gateway::GatewayClient>,
    pub(crate) join_limits: crate::client::JoinLimits,
    boot: String,
    sync_wakeup: tokio::sync::Notify,
    pub events: broadcast::Sender<Update>,
    project_cache: Mutex<projects::ProjectCache>,
    bot_slots: Arc<tokio::sync::Semaphore>,
    pub(crate) active_tickets: std::sync::Mutex<HashMap<String, watch::Sender<bool>>>,
    pub maintenance: Arc<Gate>,
    pub local_access: Arc<crate::local_access::LocalAccess>,
    pub(crate) forwards: crate::client::Forwards,
    pub(crate) write_state: watch::Sender<WriteState>,
    pub(crate) membership: watch::Sender<u64>,
    client_authority: watch::Sender<ClientMembership>,
    pub(crate) mcp_auth: mcp_auth::McpAuthState,
    pub(crate) node_join: std::sync::Mutex<Option<crate::client::NodeJoinTask>>,
    rejoin: tokio::sync::Notify,
    pub(crate) log_intake: crate::logging::RateLimit,
    health: std::sync::Mutex<health::HealthState>,
    #[allow(dead_code)]
    pub(crate) power: Arc<crate::power::PowerMonitor>,
}

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    let s = v[key]
        .as_str()
        .with_context(|| format!("{key} is required"))?;
    ensure!(!s.trim().is_empty() && s.len() <= 65536, "invalid {key}");
    Ok(s)
}

pub(crate) fn node_display_names(bundle: &NetworkState) -> BTreeMap<String, String> {
    let mut names = BTreeMap::new();
    match bundle.project() {
        Ok(view) => {
            for member in view.members {
                if member.kind == IdentityKind::Node {
                    names.insert(member.device_id, member.name);
                }
            }
        }
        Err(_) => {
            for member in bundle.genesis.members() {
                if member.kind == IdentityKind::Node {
                    names.insert(member.device_id.clone(), member.name.clone());
                }
            }
        }
    }
    names
}

pub(crate) fn active_member_nodes(bundle: &NetworkState) -> Result<Vec<(String, String)>> {
    let view = bundle.project()?;
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for (id, name) in node_display_names(bundle) {
        if view.node(&id).is_ok() && seen.insert(id.clone()) {
            out.push((id, name));
        }
    }
    Ok(out)
}

impl Runtime {
    pub async fn open(dir: &Path) -> Result<Self> {
        config::private_dir(dir)?;
        let dir = dir.to_path_buf();
        let process_lock = Arc::new(config::lock_data_dir(&dir)?);
        let cfg = Config::load(&dir)?;
        let identity = config::identity(&dir)?;
        let bootstrap_path = dir.join("bootstrap-capability.json");
        let (membership, _) = watch::channel(0u64);
        let (client_authority, _) = watch::channel((0u64, ClientAuthorityState::Initializing));
        let mut store = StoreActor::open(dir.join("node.sqlite3"), process_lock, move |s| {
            s.ensure_bootstrap_capability_file(&bootstrap_path)?;
            Ok(())
        })
        .await?;
        store.set_publication(client_authority.clone(), membership.clone());
        store.refresh_membership().await?;

        let delivery = crate::delivery::Delivery::open(&dir, identity.clone())?;
        let host = crate::discovery::Host::current();
        let local_providers = crate::providers::Local {
            switches: cfg.providers.clone(),
            bins: cfg.bins.clone(),
            env: cfg.provider_env.clone(),
        };
        let mut provider_probe_locks = BTreeMap::new();
        for p in Provider::ALL {
            provider_probe_locks.insert(p, Mutex::new(()));
        }
        let local_access = Arc::new(crate::local_access::LocalAccess::open(
            &dir,
            cfg.web_enabled,
        )?);
        let (events, _) = broadcast::channel(256);
        let (write_state, _) = watch::channel(WriteState::Writable);
        let volunteer = relay::Volunteer::new(&cfg.network, &dir);
        let forwards = crate::client::Forwards::new(&cfg.forwarding);
        let node = Self {
            settings: std::sync::Mutex::new(NodeSettings {
                roots: cfg.roots.clone(),
            }),
            config: cfg,
            delivery,
            data_dir: dir.clone(),
            providers: Arc::new(std::sync::Mutex::new(local_providers)),
            host,
            provider_probes: std::sync::Mutex::new(BTreeMap::new()),
            claude_auth_cache: std::sync::Mutex::new(None),
            claude_auth_cache_gen: std::sync::atomic::AtomicU64::new(0),
            provider_probe_locks,
            pending_provider_launches: std::sync::atomic::AtomicBool::new(false),
            config_save: Mutex::new(()),
            identity,
            store,
            net: std::sync::OnceLock::new(),
            router: Mutex::new(None),
            relay: Mutex::new(None),
            volunteer,
            notices: Notices::default(),
            background_tasks: BackgroundTasks::new(),
            sync_peers: std::sync::Mutex::new(HashMap::new()),
            removed_sync_limits: peers::RemovedSyncLimits::default(),
            mcp_forward_limits: peers::McpForwardLimits::default(),
            gateway_hub: Arc::new(crate::net::gateway::GatewayHub::default()),
            gateway_client: Arc::new(crate::net::gateway::GatewayClient::default()),
            join_limits: crate::client::JoinLimits::default(),
            boot: uuid::Uuid::new_v4().simple().to_string(),
            sync_wakeup: tokio::sync::Notify::new(),
            events,
            project_cache: Mutex::default(),
            bot_slots: Arc::new(tokio::sync::Semaphore::new(4)),
            active_tickets: std::sync::Mutex::new(HashMap::new()),
            maintenance: Arc::new(Gate::new(dir.join("update-pending.json").try_exists()?)),
            local_access,
            forwards,
            write_state,
            membership,
            client_authority,
            mcp_auth: mcp_auth::McpAuthState::default(),
            node_join: std::sync::Mutex::new(None),
            rejoin: tokio::sync::Notify::new(),
            log_intake: Default::default(),
            health: std::sync::Mutex::new(health::HealthState::new(now_ms())),
            power: Arc::new(crate::power::PowerMonitor::new()),
        };
        Ok(node)
    }

    #[cfg(test)]
    pub(crate) async fn reopen(dir: &Path) -> Result<Self> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match Self::open(dir).await {
                Ok(node) => return Ok(node),
                Err(error) if Instant::now() < deadline => {
                    tracing::debug!(%error, "waiting to reopen test store");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => return Err(error),
            }
        }
    }

    pub(crate) fn net(&self) -> Result<&Arc<crate::net::Net>> {
        self.net
            .get()
            .context("network transport is not started yet")
    }

    pub(crate) fn providers(&self) -> crate::providers::Local {
        self.providers.lock().expect("providers").clone()
    }

    #[allow(dead_code)]
    pub(crate) fn provider_env(&self, provider: Provider) -> BTreeMap<String, String> {
        self.providers().launch_env(provider)
    }

    #[allow(dead_code)]
    pub(crate) fn set_net(&self, net: Arc<crate::net::Net>) {
        let _ = self.net.set(net);
    }

    pub async fn install_membership(&self, incoming: NetworkState) -> Result<AuthorizationView> {
        let view = self.store_membership(incoming).await?;
        self.wake_sync_all();
        Ok(view)
    }

    /// A joining Node must learn the entry's return address before the first sync wakes.
    pub(crate) async fn store_membership(
        &self,
        incoming: NetworkState,
    ) -> Result<AuthorizationView> {
        let view = incoming.project()?;
        let network_id = incoming.genesis.network_id.clone();
        let changed = self
            .store
            .call("membership.install", move |s| {
                let tx = s
                    .connection
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                let changed = crate::store::install_trust_bundle_in(&tx, &network_id, &incoming)?;
                tx.commit()?;
                Ok(changed)
            })
            .await?;
        self.store.mark_membership_dirty();
        self.store.refresh_membership().await?;
        // Clients reread the directory on this notice, so a removal or a waiting recovery
        // reaches every open page without reconnecting.
        if changed {
            self.publish_reread(&view.network_id);
        }
        Ok(view)
    }

    pub(crate) fn request_rejoin(self: &Arc<Self>) {
        self.rejoin.notify_one();
    }

    pub async fn rejoin_requested(&self) {
        self.rejoin.notified().await;
    }

    pub(crate) fn client_membership(&self) -> ClientMembership {
        self.client_authority.borrow().clone()
    }

    pub(crate) fn subscribe_client_membership(&self) -> watch::Receiver<ClientMembership> {
        self.client_authority.subscribe()
    }

    #[allow(dead_code)]
    pub(crate) async fn ready_client_membership(&self) -> Result<(u64, Option<Arc<NetworkState>>)> {
        let mut rx = self.client_authority.subscribe();
        loop {
            let current = rx.borrow().clone();
            match current.1 {
                ClientAuthorityState::Ready(state) => return Ok((current.0, state)),
                ClientAuthorityState::Unavailable => bail!("membership state is unavailable"),
                ClientAuthorityState::Initializing | ClientAuthorityState::Updating => {
                    rx.changed().await.context("membership watcher closed")?;
                }
            }
        }
    }

    pub async fn has_membership(&self) -> Result<bool> {
        self.store.read("membership.has", |s| s.has_network()).await
    }

    pub async fn membership_state(&self) -> Result<NetworkState> {
        let network = self
            .store
            .read("membership.network", |s| s.network())
            .await?
            .context("personal network membership is not installed")?;
        self.store
            .read("membership.bundle", move |s| s.trust_bundle(&network))
            .await?
            .context("personal network membership bundle missing")
    }

    pub async fn recovery_since_ms(&self, recovery_key: &str) -> Result<Option<i64>> {
        let key = recovery_key.to_owned();
        self.store
            .read("membership.recovery_since", move |s| {
                crate::store::recovery_since_ms(&s.connection, &key)
            })
            .await
    }

    pub fn info(&self) -> Value {
        let device_id = self.identity.device_id().unwrap_or_default();
        json!({
            "device_id": device_id,
            "version": env!("CARGO_PKG_VERSION"),
            "data_epoch": crate::config::DATA_EPOCH,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
        })
    }

    #[allow(dead_code)]
    pub(crate) fn relay_tokens(&self) -> impl Iterator<Item = &String> {
        std::iter::empty()
    }

    pub async fn start(self: &Arc<Self>) -> Result<()> {
        if let Ok(state) = self.membership_state().await
            && state.project()?.node(&self.identity.device_id()?).is_ok()
        {
            let id = self.identity.clone();
            let network = state.genesis.network_id;
            self.store
                .call("work.reconcile", move |s| {
                    s.reconcile_interrupted_runs(&id, &network)?;
                    s.reconcile_bot_turns(&id, &network)
                })
                .await?;
        }
        self.start_network().await?;
        self.delivery.attach(Arc::downgrade(self))?;

        let sync_node = self.clone();
        self.background_tasks
            .spawn(supervise_loop("sync", move || {
                let node = sync_node.clone();
                async move { node.run_sync_loop().await }
            }))?;

        let grant_node = self.clone();
        self.background_tasks
            .spawn(supervise_loop("grant_sweep", move || {
                let node = grant_node.clone();
                async move { node.grant_sweep_loop().await }
            }))?;

        let volunteer_node = self.clone();
        self.background_tasks
            .spawn(supervise_loop("volunteer", move || {
                let node = volunteer_node.clone();
                async move { node.volunteer_loop().await }
            }))?;

        if let Some(gateway_url) = self
            .config
            .network
            .effective_gateway(self.config.forwarding.any)
        {
            let client = self.gateway_client.clone();
            let node = self.clone();
            self.background_tasks
                .spawn(supervise_loop("gateway_client", move || {
                    let client = client.clone();
                    let node = node.clone();
                    let url = gateway_url.clone();
                    async move { client.run_loop(node, url).await }
                }))?;
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub(crate) async fn handle_system_wake(&self, _wake: crate::power::WakeEvent) {
        self.sync_wakeup.notify_one();
    }

    pub(crate) async fn maintenance_idle(&self) -> Result<()> {
        Ok(())
    }

    pub(crate) fn spawn_background(
        &self,
        future: impl Future<Output = ()> + Send + 'static,
    ) -> Result<()> {
        self.background_tasks.spawn(future)
    }

    pub(crate) fn writable(&self) -> bool {
        *self.write_state.borrow() == WriteState::Writable
    }

    pub(crate) async fn write_status(&self, _network: &str) -> Result<Value> {
        Ok(json!({ "state": self.write_state.borrow().as_str() }))
    }

    pub(crate) fn publish_notice(&self, network: &str, mut payload: Value) {
        payload["notice"] = self.notices.next(network);
        let _ = self.events.send(Update {
            network_id: network.to_owned(),
            payload,
        });
    }

    pub(crate) fn publish_reread(&self, network: &str) {
        self.publish_notice(network, json!({ "type": "changed" }));
    }

    pub(crate) async fn capabilities(&self) -> Value {
        let local = self.providers();
        let execution: Vec<&str> = local.switches.execution.iter().map(|p| p.name()).collect();
        let roots = self.settings_snapshot().roots;
        let projects = self.project_paths(&roots).await;
        let (unavailable, models) = self.agent_catalog(&execution).await;
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "roots": roots, "projects": projects, "unavailable_agents":unavailable, "available_models":models,
            "relay": self.relay.lock().await.is_some(),
            "execution": execution,
            "execution_models": local.switches.execution_models.iter().map(|(k,v)| (k.name(), v)).collect::<BTreeMap<_,_>>(),
        })
    }

    pub(crate) fn wake_sync_all(&self) {
        self.sync_wakeup.notify_one();
    }

    pub(crate) async fn nodes_list(&self, network: &str) -> Result<Value> {
        let state = self.membership_state().await?;
        let self_id = self.identity.device_id()?;
        let net_owned = network.to_owned();
        let heads = self
            .store
            .read("nodes.heads", move |s| s.ticket_heads(&net_owned))
            .await?;
        let mut nodes = Vec::new();
        for (device_id, name) in active_member_nodes(&state)? {
            let local = device_id == self_id;
            let caps = if local {
                Some(self.capabilities().await)
            } else {
                let peer = device_id.clone();
                self.store
                    .read("nodes.caps", move |s| s.peer_capabilities(&peer))
                    .await?
            };
            let (max_seq, head_hash) = heads.get(&device_id).cloned().unwrap_or((0, String::new()));
            let online = if local {
                true
            } else {
                self.net()
                    .ok()
                    .is_some_and(|n| n.link(&device_id).0.is_some())
                    || self
                        .sync_peers
                        .lock()
                        .expect("sync peers")
                        .get(&device_id)
                        .and_then(|s| s.last_synced_at_ms)
                        .is_some_and(|ts| now_ms().saturating_sub(ts) <= 120_000)
            };
            nodes.push(json!({
                "device_id": device_id,
                "name": name,
                "local": local,
                "online": online,
                "revoked": false,
                "max_seq": max_seq,
                "head_hash": head_hash,
                "capabilities": caps,
            }));
        }
        Ok(json!({ "nodes": nodes }))
    }

    pub(crate) async fn rpc_mcp(
        self: &Arc<Self>,
        access: Access,
        method: &str,
        args: Value,
    ) -> Result<Value> {
        let network = access.network_id().to_owned();
        let caller = access.device_id().to_owned();
        let can_manage = access.can_manage_node();
        let local_cookie = access.local_cookie();
        let self_id = self.identity.device_id()?;
        match method {
            "nodes" => self.nodes_list(&network).await,
            "bot_list" | "bot_get" | "bot_create" | "bot_update" | "bot_send" | "bot_decide"
            | "bot_import_turn" | "bot_import_status" => self.bot_rpc(&network, method, args).await,
            "node_settings" => {
                ensure!(
                    can_manage,
                    "management permission or local operator access required"
                );
                let target = args["target_node"].as_str().unwrap_or(&self_id);
                if target == self_id {
                    self.node_settings().await
                } else {
                    let p = json!({
                        "type": "node_settings",
                        "network_id": network,
                        "subject": caller,
                    });
                    let (reply, _) = self
                        .peer_transport_request(
                            target,
                            crate::net::RPC,
                            &p,
                            Duration::from_secs(15),
                            std::convert::identity,
                        )
                        .await?;
                    Ok(reply)
                }
            }
            "configure_node" => {
                ensure!(
                    can_manage,
                    "management permission or local operator access required"
                );
                let target = args["target_node"].as_str().unwrap_or(&self_id);
                let roots: Vec<PathBuf> = serde_json::from_value(args["roots"].clone())
                    .context("roots array is required")?;
                let settings = NodeSettings { roots };
                if target == self_id {
                    self.configure_node(settings, &caller, local_cookie).await
                } else {
                    let p = json!({
                        "type": "configure_node",
                        "network_id": network,
                        "subject": caller,
                        "settings": settings,
                    });
                    let (reply, _) = self
                        .peer_transport_request(
                            target,
                            crate::net::RPC,
                            &p,
                            Duration::from_secs(15),
                            |err| {
                                err.context(vibeface_protocol::OutcomeUnknown("remote configure_node outcome unknown; re-read node_settings before retrying".into()))
                            },
                        )
                        .await?;
                    Ok(reply)
                }
            }
            "configure_provider" => {
                ensure!(
                    can_manage,
                    "management permission or local operator access required"
                );
                let target = args["target_node"].as_str().unwrap_or(&self_id);
                let mut change_val = args.clone();
                if let Some(obj) = change_val.as_object_mut() {
                    obj.remove("target_node");
                }
                let change: settings::ProviderChange = serde_json::from_value(change_val.clone())
                    .context("invalid provider settings")?;
                if target == self_id {
                    self.configure_provider(change, &caller, local_cookie).await
                } else {
                    let p = json!({
                        "type": "configure_provider",
                        "network_id": network,
                        "subject": caller,
                        "change": change_val,
                    });
                    let (reply, _) = self
                        .peer_transport_request(
                            target,
                            crate::net::RPC,
                            &p,
                            Duration::from_secs(30),
                            |err| {
                                err.context(vibeface_protocol::OutcomeUnknown("remote configure_provider outcome unknown; re-read node_settings before retrying".into()))
                            },
                        )
                        .await?;
                    Ok(reply)
                }
            }
            "probe_providers" => {
                ensure!(
                    can_manage,
                    "management permission or local operator access required"
                );
                let target = args["target_node"].as_str().unwrap_or(&self_id);
                let provider = args["provider"].as_str();
                if target == self_id {
                    self.probe_local_providers(provider).await
                } else {
                    let p = json!({
                        "type": "probe_providers",
                        "network_id": network,
                        "subject": caller,
                        "provider": provider,
                    });
                    let (reply, _) = self
                        .peer_transport_request(
                            target,
                            crate::net::RPC,
                            &p,
                            Duration::from_secs(30),
                            std::convert::identity,
                        )
                        .await?;
                    Ok(reply)
                }
            }
            "pending_joins" => {
                ensure!(
                    can_manage,
                    "management permission or local operator access required"
                );
                let target = args["target_node"].as_str().unwrap_or(&self_id);
                if target == self_id {
                    self.operator_pending_joins().await
                } else {
                    let p = json!({
                        "type": "pending_joins",
                        "network_id": network,
                        "admin": caller,
                    });
                    let (reply, _) = self
                        .peer_transport_request(
                            target,
                            crate::net::RPC,
                            &p,
                            Duration::from_secs(15),
                            std::convert::identity,
                        )
                        .await?;
                    Ok(reply)
                }
            }
            "approve_join" => {
                ensure!(
                    can_manage,
                    "management permission or local operator access required"
                );
                let target = args["target_node"].as_str().unwrap_or(&self_id);
                if target == self_id {
                    crate::client::approve_join(self, &caller, &args).await
                } else {
                    let p = json!({
                        "type": "approve_join",
                        "network_id": network,
                        "admin": caller,
                        "params": args,
                    });
                    let (reply, _) = self
                        .peer_transport_request(
                            target,
                            crate::net::RPC,
                            &p,
                            Duration::from_secs(15),
                            |err| {
                                err.context(vibeface_protocol::OutcomeUnknown("remote approve_join outcome unknown; re-read pending_joins before retrying".into()))
                            },
                        )
                        .await?;
                    Ok(reply)
                }
            }
            "ticket_create" => {
                let params: tickets::TicketCreateParams =
                    serde_json::from_value(args).context("invalid ticket_create params")?;
                ensure!(
                    !params
                        .call_ref
                        .as_deref()
                        .is_some_and(|id| id.starts_with("dispatch-proposal-")),
                    "proposal references are reserved for reviewed Bot decisions"
                );
                let detail = self.ticket_create(&network, &caller, params).await?;
                Ok(serde_json::to_value(detail)?)
            }
            "ticket_list" => {
                if args.get("call_ref").is_some() {
                    ensure!(
                        args.get("state").is_none(),
                        "receipt lookup must include every ticket state"
                    );
                    let ticket = self
                        .ticket_receipt(
                            &network,
                            field(&args, "target_node")?,
                            field(&args, "call_ref")?,
                        )
                        .await?;
                    return Ok(json!({ "tickets": ticket.into_iter().collect::<Vec<_>>() }));
                }
                let state = args["state"]
                    .as_str()
                    .map(|s| s.parse::<TicketState>())
                    .transpose()
                    .map_err(|_| anyhow::anyhow!("invalid ticket state"))?;
                let target_node = args["target_node"].as_str().map(str::to_owned);
                let limit = args["limit"].as_u64().unwrap_or(50) as usize;
                let items = self
                    .ticket_list(&network, state, target_node, limit)
                    .await?;
                Ok(json!({ "tickets": items }))
            }
            "ticket_get" => {
                let ticket_id = field(&args, "ticket_id")?;
                let detail = self.ticket_get(&network, ticket_id).await?;
                Ok(serde_json::to_value(detail)?)
            }
            "ticket_cancel" => {
                let ticket_id = field(&args, "ticket_id")?;
                let reason = args["reason"].as_str().map(str::to_owned);
                let cancelled_by = if let Some(cookie) = local_cookie {
                    let session = self.local_access.session(cookie, &self_id, &network)?;
                    ensure!(
                        session.device_id == caller,
                        "local session identity changed"
                    );
                    &self_id
                } else {
                    &caller
                };
                let detail = self
                    .ticket_cancel(&network, cancelled_by, ticket_id, reason)
                    .await?;
                Ok(serde_json::to_value(detail)?)
            }
            "ticket_logs" => {
                let ticket_id = field(&args, "ticket_id")?;
                let offset = args["offset"].as_u64();
                let limit = args["limit"].as_u64().map(|n| n as usize);
                let tail = args["tail"].as_bool().unwrap_or(false);
                let res = self
                    .ticket_logs(&network, ticket_id, offset, limit, tail)
                    .await?;
                Ok(serde_json::to_value(res)?)
            }
            "node_chat" => {
                let req: vibeface_protocol::tickets::NodeChatRequest =
                    serde_json::from_value(args).context("invalid node_chat params")?;
                let res = self.node_chat(&network, req).await?;
                Ok(serde_json::to_value(res)?)
            }
            _ => bail!("unknown RPC method '{method}'"),
        }
    }

    pub(crate) async fn rpc(
        self: &Arc<Self>,
        access: Access,
        command: BusinessInput,
    ) -> Result<Value> {
        let cmd = match command {
            Ok(c) => c,
            Err(BusinessRejection::MethodField {
                error: BusinessMethodError::Required,
                ..
            }) => bail!("method is required"),
            Err(BusinessRejection::MethodField {
                error: BusinessMethodError::Invalid,
                ..
            }) => bail!("invalid method"),
            Err(BusinessRejection::UnsupportedName { .. }) => bail!("unsupported method"),
        };
        self.rpc_mcp(access, cmd.wire_name(), cmd.params().value().clone())
            .await
    }

    pub(crate) fn share_link(&self) -> Result<vibeface_secure::link::NodeLink> {
        self.net()?.share_link()
    }

    pub(crate) fn join_changed(&self, network: &str) {
        self.publish_notice(network, json!({ "type": "joins" }));
    }

    pub(crate) fn mesh_roles(&self) -> Vec<crate::net::mesh::record::Role> {
        let url = &self.config.public_url;
        let reachable = reqwest::Url::parse(url).is_ok_and(|parsed| {
            self.config.network.mesh.allow_private || crate::net::mesh::public_host(&parsed)
        });
        let gateway = (self.config.web_enabled
            && self.config.forwarding.any
            && reachable
            && crate::net::mesh::record::gateway_url(url).is_ok())
        .then(|| crate::net::mesh::record::Role::Gateway { url: url.clone() });
        gateway
            .into_iter()
            .chain(self.relay_role())
            .chain(self.delivery.mesh_role())
            .collect()
    }

    pub(crate) async fn peer_health(&self) -> Vec<crate::maintenance::PeerHealth> {
        let mut out = Vec::new();
        let Ok(state) = self.membership_state().await else {
            return out;
        };
        let names = node_display_names(&state);
        let Ok((_, peers)) = self.member_peers().await else {
            return out;
        };
        let sync: Vec<(String, Option<i64>)> = {
            let guard = self.sync_peers.lock().expect("sync peers");
            peers
                .iter()
                .map(|p| (p.clone(), guard.get(p).and_then(|s| s.last_synced_at_ms)))
                .collect()
        };
        for (peer, synced_ms) in sync {
            let (kind, _) = self
                .net()
                .ok()
                .map(|n| n.link(&peer))
                .unwrap_or((None, None));
            let name = names.get(&peer).cloned().unwrap_or_default();
            out.push(crate::maintenance::PeerHealth {
                device_id: peer,
                path: kind,
                name,
                reachable: synced_ms.map(|_| true),
                synced_ms,
                rtt_ms: None,
                path_changes: 0,
                disconnects: 0,
                redials: 0,
                last_error: None,
            });
        }
        out
    }

    pub(crate) fn network_health(&self) -> Option<crate::maintenance::NetworkHealth> {
        let net = self.net().ok()?;
        Some(crate::maintenance::NetworkHealth {
            home_relays: net.home_relays(),
            last_change: net.last_network_change(),
        })
    }

    pub(crate) fn confirm_writable(&self) -> Result<()> {
        ensure!(self.writable(), "Node is currently read-only");
        Ok(())
    }

    pub(crate) async fn diagnostics(&self) -> Result<Value> {
        self.read_health().await
    }

    pub(crate) async fn entrances(&self) -> Result<Vec<crate::net::SignedAddress>> {
        let state = self.membership_state().await?;
        let network = state.genesis.network_id.clone();
        let view = state.project()?;
        let local = self.identity.device_id()?;
        view.node(&local)?;
        self.refresh_own_address(&network).await?;
        let mut records = self
            .store
            .read("runtime.entrances", |s| s.address_book())
            .await?
            .into_iter()
            .filter_map(|signed| {
                let record = signed.open(&network).ok()?;
                view.node(&record.device_id).ok()?;
                Some((record.device_id != local, signed))
            })
            .collect::<Vec<_>>();
        records.sort_by_key(|(other, _)| *other);
        Ok(records
            .into_iter()
            .take(peers::MAX_ADDRESS_RECORDS)
            .map(|(_, signed)| signed)
            .collect())
    }

    pub(crate) fn mesh_gateways(&self) -> Vec<String> {
        let Some(mesh) = self.net().ok().and_then(|n| n.mesh()) else {
            return Vec::new();
        };
        mesh.records()
            .into_iter()
            .flat_map(|r| r.record.roles)
            .filter_map(|role| match role {
                crate::net::mesh::record::Role::Gateway { url } => Some(url),
                _ => None,
            })
            .collect()
    }

    pub(crate) async fn edit_mesh_bootstrap(
        &self,
        add: &[String],
        remove: &[String],
    ) -> Result<()> {
        let _save = self.config_save.lock().await;
        let mut cfg = Config::load(&self.data_dir)?;
        cfg.network.mesh.edit_bootstrap(add, remove)?;
        cfg.save(&self.data_dir)?;
        if let Some(mesh) = self.net().ok().and_then(|net| net.mesh()) {
            mesh.set_bootstrap(cfg.network.mesh.bootstrap).await;
        }
        Ok(())
    }

    pub(crate) async fn health_status(&self) -> Value {
        self.read_health()
            .await
            .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }))
    }

    pub async fn shutdown(&self) {
        let active: Vec<_> = self
            .active_tickets
            .lock()
            .expect("active_tickets")
            .values()
            .cloned()
            .collect();
        for tx in active {
            let _ = tx.send(true);
        }
        self.delivery.shutdown().await;
        self.background_tasks.shutdown().await;
        if let Ok(net) = self.net() {
            net.close().await;
        }
        if let Some(router) = self.router.lock().await.take() {
            let _ = router.shutdown().await;
        }
        if let Some(relay) = self.relay.lock().await.take() {
            relay.shutdown().await;
        }
        self.store.shutdown().await;
    }
}

#[cfg(test)]
mod rpc_auth_tests {
    use super::*;

    #[tokio::test]
    async fn non_manager_user_is_denied_on_settings_probe_and_join_rpcs() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vf-rpc-auth-{}", uuid::Uuid::new_v4()));
        config::private_dir(&dir)?;
        let ws = dir.join("ws");
        std::fs::create_dir_all(&ws)?;
        let id = LocalIdentity::generate();
        vibeface_bridge::platform::privatefs::write_atomic(
            &dir.join("identity.json"),
            &zeroize::Zeroizing::new(serde_json::to_vec_pretty(&id)?),
        )?;
        let mut cfg = Config::local("127.0.0.1:0".parse()?, vec![ws], false);
        cfg.web_enabled = false;
        cfg.save(&dir)?;
        vibeface_bridge::platform::privatefs::write_atomic(
            &dir.join("data-epoch.json"),
            &serde_json::to_vec(&json!({ "data_epoch": config::DATA_EPOCH }))?,
        )?;
        let node = Arc::new(Runtime::open(&dir).await?);

        let non_manager = Access::User {
            network_id: "net-test".into(),
            scope: UserScope::Network,
            device_id: "a".repeat(64),
            can_manage_node: false,
            local_cookie: None,
        };
        for (method, args) in [
            ("node_settings", json!({})),
            ("configure_node", json!({ "roots": [] })),
            ("configure_provider", json!({ "provider": "codex" })),
            ("probe_providers", json!({})),
            ("pending_joins", json!({})),
            ("approve_join", json!({ "join_id": "abc" })),
        ] {
            let err = node
                .rpc_mcp(non_manager.clone(), method, args)
                .await
                .expect_err(&format!("{method} must reject non-manager"));
            assert!(
                err.to_string().contains("management permission"),
                "unexpected error for {method}: {err:#}"
            );
        }

        // Verify peer member Node can execute configure_node/configure_provider (remote MCP path),
        // while an unknown non-member outsider is rejected.
        let peer = LocalIdentity::generate();
        let outsider = LocalIdentity::generate();
        let state = id.sign_network_fixture(1, vec![id.device_id()?, peer.device_id()?])?;
        let mut events = node.events.subscribe();
        node.install_membership(state.clone()).await?;
        let update = events.try_recv()?;
        assert_eq!(update.network_id, state.genesis.network_id);
        assert_eq!(update.payload["type"], "changed");
        node.install_membership(state).await?;
        assert!(events.try_recv().is_err(), "unchanged membership is quiet");
        let ws_path = dir.join("ws");
        node.configure_node(
            NodeSettings {
                roots: vec![ws_path.clone()],
            },
            &peer.device_id()?,
            None,
        )
        .await?;
        assert!(
            node.configure_node(
                NodeSettings {
                    roots: vec![ws_path],
                },
                &outsider.device_id()?,
                None,
            )
            .await
            .is_err()
        );

        node.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn active_member_nodes_includes_post_genesis_granted_node_and_excludes_revoked() -> Result<()> {
        let genesis_node = LocalIdentity::generate();
        let granted_node = LocalIdentity::generate();
        let mut state = genesis_node.sign_network_fixture(1, vec![genesis_node.device_id()?])?;
        let admin = genesis_node.fixture_admin();
        let view = state.project()?;
        let new_member = crate::identity::Member::node(&granted_node, "t3os-1")?;
        state.append(crate::identity::GovernanceEvent::grant(
            &admin, &view, new_member,
        )?)?;

        let granted_id = granted_node.device_id()?;
        let names = node_display_names(&state);
        assert_eq!(names.get(&granted_id).map(String::as_str), Some("t3os-1"));
        let active = active_member_nodes(&state)?;
        assert!(
            active
                .iter()
                .any(|(id, name)| id == &granted_id && name == "t3os-1")
        );

        let view2 = state.project()?;
        let rev = crate::identity::Revocation::new(&granted_id, None)?;
        state.append(crate::identity::GovernanceEvent::revoke(
            &admin, &view2, rev,
        )?)?;
        let active_after = active_member_nodes(&state)?;
        assert!(!active_after.iter().any(|(id, _)| id == &granted_id));
        Ok(())
    }
}
