//! The relay this Node runs and the ones it adopts. `configure_relay` opens or closes the relay
//! while the Node runs; an open relay is announced on the mesh only after a neighbor reached it
//! from outside. Other Nodes' open relays join the relay map while they rank among the best.
use super::*;
use crate::clock::now_ms;
use crate::net::{
    self, NetworkConfig,
    mesh::record::{Access as RelayAccessKind, Role},
    relay::{Hold, RelayDb, RelayGrant, Usage},
};
use serde::{Deserialize, Serialize};
use std::{
    net::SocketAddr,
    num::{NonZeroU32, NonZeroUsize},
};

const DEFAULT_LISTEN: &str = "0.0.0.0:3340";
const DEFAULT_RATE: u32 = 16 * 1024;
const DEFAULT_MAX_CLIENTS: usize = 128;
const DEFAULT_MAX_CLIENTS_PER_IP: usize = 8;
/// Waits between outside checks while no neighbor is there to ask.
const NO_NEIGHBOR_RETRY: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_secs(10)
};
const PROBE_RETRY: Duration = if cfg!(test) {
    Duration::from_millis(300)
} else {
    Duration::from_secs(60)
};
const PROBE_RETRY_MAX: Duration = Duration::from_secs(1800);
/// An announced relay is checked from outside again this often.
const PROBE_AGAIN: Duration = Duration::from_secs(1800);
const ADOPT_EVERY: Duration = Duration::from_secs(300);
const GRANT_LIFETIME: Duration = Duration::from_secs(24 * 3600);
const GRANT_MAX_BYTES: u64 = 4 << 30;
/// Grants one member holds at once; a newer one retires the oldest, so a member cannot take
/// every relay slot with endpoints of its own.
const GRANTS_PER_MEMBER: usize = 8;
/// Table changes re-rank the relays at most this often.
const ADOPT_GAP: Duration = Duration::from_secs(60);
/// Grant-admitted connections are checked again this often, for grants that expired.
const GRANT_SWEEP: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RelayStatus {
    Off,
    Checking,
    Announced,
    Unreachable,
}

struct State {
    status: RelayStatus,
    error: Option<String>,
    /// The URL a neighbor reached, which the record announces.
    announced: Option<String>,
}

/// The relay settings in effect, which start from `config.json` and follow `configure_relay`.
pub(crate) struct Volunteer {
    network: std::sync::Mutex<NetworkConfig>,
    state: std::sync::Mutex<State>,
    pub(super) usage: Arc<Usage>,
    wake: tokio::sync::Notify,
    /// Each issuing member's live grants, newest last, as `(endpoint, expires_at_ms)`. Kept in
    /// memory: a restart retires them all and the app asks again on its next session.
    grants: std::sync::Mutex<HashMap<String, std::collections::VecDeque<(String, u64)>>>,
}

impl Volunteer {
    pub(super) fn new(network: &NetworkConfig, data_dir: &Path) -> Self {
        let db = match RelayDb::open(&data_dir.join("mesh.sqlite3")) {
            Ok(db) => Some(db),
            Err(error) => {
                tracing::warn!(event = "relay.db_unavailable", %error);
                None
            }
        };
        let status = if volunteering(network) {
            RelayStatus::Checking
        } else {
            RelayStatus::Off
        };
        Self {
            network: std::sync::Mutex::new(network.clone()),
            state: std::sync::Mutex::new(State {
                status,
                error: None,
                announced: None,
            }),
            usage: Usage::new(db),
            wake: tokio::sync::Notify::new(),
            grants: Default::default(),
        }
    }

    fn set(&self, status: RelayStatus, error: Option<String>, announced: Option<String>) {
        *self.state.lock().expect("relay state") = State {
            status,
            error,
            announced,
        };
    }
}

fn volunteering(network: &NetworkConfig) -> bool {
    network.relay_open && network.relay_listen.is_some()
}

/// `configure_relay`'s parameters.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    volunteer: bool,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    listen: Option<SocketAddr>,
    #[serde(default)]
    rate: Option<NonZeroU32>,
    #[serde(default)]
    max_clients: Option<NonZeroUsize>,
    #[serde(default)]
    max_clients_per_ip: Option<NonZeroUsize>,
}

/// Stops volunteering: the relay no longer admits any device and its limits go. A relay kept
/// for its blocked devices goes on running for the personal network; otherwise it stops, and
/// its URL goes too. A relay that was not volunteering is left as it is, operator token and all.
fn close(network: &mut NetworkConfig) {
    if !network.relay_open {
        return;
    }
    network.relay_open = false;
    network.relay_rate = None;
    network.relay_max_clients = None;
    network.relay_max_clients_per_ip = None;
    if network.relay_blocked.is_empty() {
        network.relay_listen = None;
        network.relay_url = None;
    }
}

impl Runtime {
    /// The relay settings in effect.
    pub(crate) fn relay_config(&self) -> NetworkConfig {
        self.volunteer
            .network
            .lock()
            .expect("relay settings")
            .clone()
    }

    pub(crate) fn relay_settings(&self) -> Result<Value> {
        let network = self.relay_config();
        let state = self.volunteer.state.lock().expect("relay state");
        let volunteer = volunteering(&network);
        Ok(json!({
            "volunteer": volunteer,
            "url": network.own_relay()?.map(|url| url.to_string()),
            "listen": network.relay_listen.map(|listen| listen.to_string()),
            "rate": network.relay_rate.map_or(0, NonZeroU32::get),
            "max_clients": network.relay_max_clients.map_or(0, NonZeroUsize::get),
            "max_clients_per_ip": network.relay_max_clients_per_ip.map_or(0, NonZeroUsize::get),
            "status": if volunteer { state.status } else { RelayStatus::Off },
            "error": state.error,
        }))
    }

    /// Opens this Node's relay to everyone or closes it, saves the settings and restarts the
    /// relay without restarting the endpoint. A relay that cannot start is closed again and the
    /// answer carries why.
    pub(crate) async fn configure_relay(self: &Arc<Self>, params: Value) -> Result<Value> {
        let change: Change = serde_json::from_value(params).context("invalid relay settings")?;
        let _save = self.config_save.lock().await;
        let previous = self.relay_config();
        let mut next = previous.clone();
        if change.volunteer {
            ensure!(
                previous.relay_operator_token.is_none(),
                "this relay admits by operator token; remove it before opening the relay"
            );
            let listen = match change.listen.or(previous.relay_listen) {
                Some(listen) => listen,
                None => DEFAULT_LISTEN.parse()?,
            };
            next.relay_listen = Some(listen);
            next.relay_url = match change.url {
                Some(url) => Some(url),
                None => match &previous.relay_url {
                    Some(url) => Some(url.clone()),
                    None => self.public_relay_url(listen),
                },
            };
            next.relay_open = true;
            next.relay_rate = change
                .rate
                .or(previous.relay_rate)
                .or(NonZeroU32::new(DEFAULT_RATE));
            next.relay_max_clients = change
                .max_clients
                .or(previous.relay_max_clients)
                .or(NonZeroUsize::new(DEFAULT_MAX_CLIENTS));
            next.relay_max_clients_per_ip = change
                .max_clients_per_ip
                .or(previous.relay_max_clients_per_ip)
                .or(NonZeroUsize::new(DEFAULT_MAX_CLIENTS_PER_IP));
            if next.relay_url.is_none() && listen.ip().is_unspecified() {
                bail!("no public address of this Node is known; give the relay's URL");
            }
        } else {
            close(&mut next);
        }
        next.validate()?;
        self.save_relay(&next)?;
        let error = match self.restart_relay(&previous, &next).await {
            Ok(()) => None,
            Err(error) => {
                let message = format!("{error:#}");
                tracing::warn!(event = "relay.start_failed", error = %message);
                let closed = {
                    let mut closed = next.clone();
                    close(&mut closed);
                    closed
                };
                self.save_relay(&closed)?;
                let _ = self.restart_relay(&next, &closed).await;
                Some(message)
            }
        };
        let status = if volunteering(&self.relay_config()) {
            RelayStatus::Checking
        } else {
            RelayStatus::Off
        };
        self.volunteer.set(status, error, None);
        self.volunteer.wake.notify_one();
        if let Some(mesh) = self.net().ok().and_then(|net| net.mesh()) {
            mesh.set_roles(self.mesh_roles());
        }
        self.relay_settings()
    }

    /// Where devices elsewhere reach a relay on `listen`: the public host name of this Node's
    /// web address, else a public IPv4 address the endpoint has seen for itself.
    fn public_relay_url(&self, listen: SocketAddr) -> Option<String> {
        let port = listen.port();
        if let Ok(url) = reqwest::Url::parse(&self.config.public_url)
            && net::mesh::public_host(&url)
            && let Some(host) = url.host_str()
        {
            return Some(format!("http://{host}:{port}"));
        }
        let net = self.net().ok()?;
        net.addr()
            .ip_addrs()
            .find(|addr| addr.is_ipv4() && crate::fetch::public(addr.ip()))
            .map(|addr| format!("http://{}:{port}", addr.ip()))
    }

    /// Writes the relay fields of `network` to `config.json`; the caller holds `config_save`.
    fn save_relay(&self, network: &NetworkConfig) -> Result<()> {
        let mut config = crate::config::Config::load(&self.data_dir)?;
        config.network.relay_listen = network.relay_listen;
        config.network.relay_url.clone_from(&network.relay_url);
        config
            .network
            .relay_operator_token
            .clone_from(&network.relay_operator_token);
        config.network.relay_open = network.relay_open;
        config.network.relay_rate = network.relay_rate;
        config.network.relay_max_clients = network.relay_max_clients;
        config.network.relay_max_clients_per_ip = network.relay_max_clients_per_ip;
        config
            .network
            .relay_blocked
            .clone_from(&network.relay_blocked);
        config.validate()?;
        config.save(&self.data_dir)?;
        *self.volunteer.network.lock().expect("relay settings") = network.clone();
        Ok(())
    }

    /// Replaces the relay `previous` ran with the one `next` runs, and its URL in the relay map.
    async fn restart_relay(
        self: &Arc<Self>,
        previous: &NetworkConfig,
        next: &NetworkConfig,
    ) -> Result<()> {
        let Ok(net) = self.net().cloned() else {
            return Ok(());
        };
        if let Some(relay) = self.relay.lock().await.take() {
            relay.shutdown().await;
        }
        let (old, new) = (previous.own_relay()?, next.own_relay()?);
        if old != new {
            let configured = |url: &iroh::RelayUrl| {
                self.config
                    .network
                    .relays
                    .iter()
                    .any(|relay| net::relay_url(&relay.url).is_ok_and(|known| known == *url))
            };
            if let Some(old) = old.filter(|url| !configured(url)) {
                net.remove_relay(&old).await;
            }
            if let Some(new) = new {
                net.insert_relay(new, None).await;
            }
        }
        self.start_relay().await
    }

    /// Starts the relay the settings in effect describe, if any.
    pub(super) async fn start_relay(self: &Arc<Self>) -> Result<()> {
        let network = self.relay_config();
        let Some(listen) = network.relay_listen else {
            return Ok(());
        };
        let access = peers::RelayAccess::new(Arc::downgrade(self));
        let relay = net::spawn_relay(
            listen,
            Arc::new(access),
            network.relay_rate,
            network.relay_max_clients_per_ip,
            self.volunteer.usage.clone(),
        )
        .await?;
        tracing::info!(event = "relay.started", %listen, "relay started");
        *self.relay.lock().await = Some(relay);
        Ok(())
    }

    /// A grant for `endpoint`, the transport key of `issuer`'s app, to use the relay this Node
    /// runs for a day and up to `GRANT_MAX_BYTES`, with when it expires and this Node's clock, so
    /// the app can tell how long it lasts on its own clock; all but the clock `null` when it runs
    /// none.
    pub(crate) async fn relay_grant(&self, issuer: &str, endpoint: &str) -> Result<Value> {
        vibeface_secure::validate_device_id(endpoint)?;
        let url = self.relay_config().own_relay()?;
        let (Some(url), true) = (url, self.relay.lock().await.is_some()) else {
            return Ok(
                json!({"relay_url":null,"grant":null,"expires_at_ms":null,"now_ms":now_ms() as u64}),
            );
        };
        let (grant, expires_at_ms) = self.issue_grant(issuer, endpoint, GRANT_MAX_BYTES)?;
        // A grant this one retired admits no new connection, and loses the one it has.
        self.close_unheld_grants().await;
        Ok(json!({
            "relay_url": url.to_string(),
            "grant": grant,
            "expires_at_ms": expires_at_ms,
            "now_ms": now_ms() as u64,
        }))
    }

    /// Signs a grant and lists its endpoint among `issuer`'s; past `GRANTS_PER_MEMBER` the
    /// oldest endpoint stops admitting. Asking again for a listed endpoint makes it the newest.
    fn issue_grant(&self, issuer: &str, endpoint: &str, max_bytes: u64) -> Result<(String, u64)> {
        let expires_at_ms = now_ms() as u64 + GRANT_LIFETIME.as_millis() as u64;
        let token = RelayGrant {
            v: 1,
            relay: self.identity.device_id()?,
            issuer: issuer.to_owned(),
            endpoint: endpoint.to_owned(),
            expires_at_ms,
            max_bytes: Some(max_bytes),
        }
        .token(|payload| {
            self.identity
                .sign_payload(net::relay::GRANT_DOMAIN, payload)
        })?;
        let now = now_ms() as u64;
        let mut grants = self.volunteer.grants.lock().expect("relay grants");
        let held = grants.entry(issuer.to_owned()).or_default();
        held.retain(|(other, expires)| other != endpoint && *expires > now);
        held.push_back((endpoint.to_owned(), expires_at_ms));
        while held.len() > GRANTS_PER_MEMBER {
            held.pop_front();
        }
        Ok((token, expires_at_ms))
    }

    /// The relay role this Node announces once a neighbor reached its open relay.
    pub(super) fn relay_role(&self) -> Option<Role> {
        let network = self.relay_config();
        let state = self.volunteer.state.lock().expect("relay state");
        if !volunteering(&network) || state.status != RelayStatus::Announced {
            return None;
        }
        Some(Role::Relay {
            url: state.announced.clone()?,
            access: RelayAccessKind::Open,
            rate: network.relay_rate.map_or(0, NonZeroU32::get),
            max_clients: network
                .relay_max_clients
                .map_or(0, |max| u32::try_from(max.get()).unwrap_or(u32::MAX)),
            offer: None,
        })
    }

    /// The grant `token` carries for `device` while it admits, with the bytes it allows: this
    /// Node signed it, it is still among its issuer's latest, it has not expired, and the device
    /// has bytes left in the store. The relay's usage holds what live connections spent.
    fn held_grant(&self, token: &str, device: &str) -> Option<(RelayGrant, u64)> {
        let own = self.identity.device_id().ok()?;
        let grant = RelayGrant::open(token, &own, device, now_ms() as u64).ok()?;
        let listed = self
            .volunteer
            .grants
            .lock()
            .expect("relay grants")
            .get(&grant.issuer)
            // An older grant for a listed endpoint stays good: the app keeps the one its relay
            // connection opened with until it nears expiry.
            .is_some_and(|held| held.iter().any(|(endpoint, _)| *endpoint == grant.endpoint));
        let max = grant.max_bytes.unwrap_or(u64::MAX);
        let used = match self.volunteer.usage.db() {
            Some(db) => db.bytes(device).ok()?,
            None => 0,
        };
        (listed && used < max).then_some((grant, max))
    }

    async fn relay_membership_view(&self) -> Result<crate::identity::AuthorizationView> {
        if let (_, super::ClientAuthorityState::Ready(Some(state))) = self.client_membership() {
            return state.project();
        }
        self.store
            .read("relay.membership_state", |store| store.public_state())
            .await?
            .project()
    }

    /// What `token`, a relay grant, admits `device` under, while the member who asked for it
    /// still is one: removing a device retires the grants it got.
    pub(super) async fn grant_admits(&self, token: &str, device: &str) -> Option<Hold> {
        let (grant, max_bytes) = self.held_grant(token, device)?;
        self.relay_membership_view()
            .await
            .is_ok_and(|view| view.client(&grant.issuer).is_ok())
            .then_some(Hold {
                issuer: grant.issuer,
                max_bytes,
            })
    }

    /// Closes the relay connections grants admitted whose grant no longer holds: retired by
    /// newer ones, expired, or issued by a device that is no longer a member.
    pub(super) async fn close_unheld_grants(&self) -> usize {
        // A membership read that fails says nothing about the issuers; closing on it would cut
        // every granted phone off over a transient store error, so only membership is not
        // checked this round.
        let view = match self.relay_membership_view().await {
            Ok(view) => Some(view),
            Err(error) => {
                tracing::warn!(event = "relay.grant_membership_unread", error = %format!("{error:#}"), "could not read the membership; relay grants were checked without it");
                None
            }
        };
        let now = now_ms() as u64;
        let grants = {
            let mut grants = self.volunteer.grants.lock().expect("relay grants");
            grants.retain(|_, held| {
                held.retain(|(_, expires)| *expires > now);
                !held.is_empty()
            });
            grants.clone()
        };
        let closed = self.volunteer.usage.close_unheld(|issuer, endpoint| {
            view.as_ref().is_none_or(|view| view.client(issuer).is_ok())
                && grants
                    .get(issuer)
                    .is_some_and(|held| held.iter().any(|(listed, _)| listed == endpoint))
        });
        if closed > 0 {
            tracing::info!(
                event = "relay.grants_closed",
                closed,
                "closed relay connections whose grant ended"
            );
        }
        closed
    }

    /// Closes grant-admitted connections as soon as the membership changes, and those whose
    /// grant expired every `GRANT_SWEEP`.
    pub(super) async fn grant_sweep_loop(self: Arc<Self>) {
        let mut authority = self.subscribe_client_membership();
        loop {
            tokio::select! {
                changed = authority.changed() => if changed.is_err() { return },
                _ = tokio::time::sleep(GRANT_SWEEP) => {}
            }
            self.close_unheld_grants().await;
        }
    }

    /// Asks a mesh neighbor to reach the open relay from outside, and announces it once one
    /// did; retries with backoff when none could.
    pub(super) async fn volunteer_loop(self: Arc<Self>) {
        let mut wait: Option<Duration> = Some(Duration::ZERO);
        let mut retry = PROBE_RETRY;
        let mut checked: Option<String> = None;
        loop {
            match wait {
                Some(wait) => tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = self.volunteer.wake.notified() => {}
                },
                None => self.volunteer.wake.notified().await,
            }
            let network = self.relay_config();
            let url = match volunteering(&network).then(|| network.own_relay()) {
                Some(Ok(Some(url))) => url.to_string(),
                _ => {
                    wait = None;
                    checked = None;
                    continue;
                }
            };
            if checked.as_ref() != Some(&url) {
                retry = PROBE_RETRY;
                checked = Some(url.clone());
            }
            let mesh = self.net().ok().and_then(|net| net.mesh());
            let result = match &mesh {
                None => Err(anyhow::anyhow!(
                    "the mesh is off, so no neighbor can reach the relay"
                )),
                Some(mesh) if mesh.neighbors().is_empty() => {
                    wait = Some(NO_NEIGHBOR_RETRY);
                    continue;
                }
                Some(mesh) => net::relay::probe_through(mesh, &url).await,
            };
            // The settings changed while a neighbor was checking; check the new ones.
            if self
                .relay_config()
                .own_relay()
                .ok()
                .flatten()
                .map(|url| url.to_string())
                != Some(url.clone())
                || !volunteering(&self.relay_config())
            {
                wait = Some(Duration::ZERO);
                continue;
            }
            match result {
                Ok(()) => {
                    tracing::info!(event = "relay.announced", %url, "a neighbor reached the relay");
                    self.volunteer.set(RelayStatus::Announced, None, Some(url));
                    wait = Some(PROBE_AGAIN);
                    retry = PROBE_RETRY;
                }
                Err(error) => {
                    let message = format!("{error:#}");
                    tracing::info!(event = "relay.unreachable", %url, error = %message);
                    self.volunteer
                        .set(RelayStatus::Unreachable, Some(message), None);
                    wait = Some(retry);
                    retry = (retry * 2).min(PROBE_RETRY_MAX);
                }
            }
            if let Some(mesh) = mesh {
                mesh.set_roles(self.mesh_roles());
            }
        }
    }

    /// Keeps the bootstrap nodes' relays and the best open relays the mesh announces in the
    /// relay map, re-ranked every five minutes and when the records change.
    pub(super) async fn adopt_loop(self: Arc<Self>) {
        let Ok(net) = self.net().cloned() else { return };
        let Some(mesh) = net.mesh() else { return };
        let Some(db) = self.volunteer.usage.db().cloned() else {
            return;
        };
        let allow_private = self.config.network.mesh.allow_private;
        let mut changes = mesh.changes();
        let mut moved = net.network_changes();
        loop {
            let started = Instant::now();
            let own = self.relay_config().own_relay().ok().flatten();
            let own_device = self.identity.device_id().unwrap_or_default();
            net.set_bootstrap_relays(mesh.bootstrap_relays()).await;
            if let Err(error) = db.prune() {
                tracing::warn!(event = "relay.prune_failed", %error);
            }
            let candidates =
                net::relay::candidates(&mesh.records(), &own_device, own.as_ref(), allow_private);
            let check =
                |url: String| async move { net::relay::check_relay(&url, allow_private).await };
            match net::relay::adopt(&net, &db, candidates, check).await {
                Ok(adopted) => tracing::debug!(event = "relay.adopted", count = adopted.len()),
                Err(error) => tracing::warn!(event = "relay.adopt_failed", %error),
            }
            adopt_wait(started.into(), &mut changes, &mut moved).await;
        }
    }
}

/// Until the next ranking: `ADOPT_EVERY` after `started`, or sooner when the mesh records or
/// this Node's network change, though never within `ADOPT_GAP`. Relays ranked from the old
/// network may not be the best ones from the new; a change during the gap is kept for after it.
async fn adopt_wait<A, B>(
    started: tokio::time::Instant,
    changes: &mut tokio::sync::watch::Receiver<A>,
    moved: &mut tokio::sync::watch::Receiver<B>,
) {
    tokio::time::sleep_until(started + ADOPT_GAP).await;
    tokio::select! {
        _ = tokio::time::sleep_until(started + ADOPT_EVERY) => {}
        changed = changes.changed() => if changed.is_err() {
            tokio::time::sleep(ADOPT_EVERY).await;
        },
        changed = moved.changed() => if changed.is_err() {
            tokio::time::sleep(ADOPT_EVERY).await;
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_support::initialize_node;

    async fn node(network: NetworkConfig) -> Result<(Arc<Runtime>, PathBuf)> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts/relay-tests")
            .join(format!("node-{}", uuid::Uuid::new_v4()));
        config::private_dir(&dir)?;
        let mut configuration = Config::local("127.0.0.1:0".parse()?, vec![], false);
        configuration.network = network;
        configuration.providers.codex_app_server.socket = Some(dir.join("unavailable.sock"));
        initialize_node(&dir, &configuration, &LocalIdentity::generate())?;
        let node = Arc::new(Runtime::open(&dir).await?);
        node.start_network().await?;
        Ok((node, dir))
    }

    fn free_port() -> Result<u16> {
        Ok(std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port())
    }

    async fn until(what: &str, mut done: impl FnMut() -> bool) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(30), async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .with_context(|| format!("timed out waiting until {what}"))
    }

    /// A network change right after a ranking waits out the gap, then ranks again at once.
    #[tokio::test(start_paused = true)]
    async fn a_network_change_reranks_relays_no_sooner_than_the_gap() {
        let (_mesh, mut changes) = tokio::sync::watch::channel(0u64);
        let (moved_tx, mut moved) = tokio::sync::watch::channel(0u8);
        let started = tokio::time::Instant::now();
        moved_tx.send_replace(1);
        adopt_wait(started, &mut changes, &mut moved).await;
        assert_eq!(started.elapsed(), ADOPT_GAP);
        let started = tokio::time::Instant::now();
        adopt_wait(started, &mut changes, &mut moved).await;
        assert_eq!(started.elapsed(), ADOPT_EVERY, "nothing changed");
    }

    /// A Node running a relay grants one endpoint a day on it, for a member who stays one and
    /// holds at most `GRANTS_PER_MEMBER`; one running none grants nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_grant_admits_only_the_endpoint_it_names() -> Result<()> {
        let listen: SocketAddr = format!("127.0.0.1:{}", free_port()?).parse()?;
        let (relaying, dir) = node(NetworkConfig {
            bind: Some("127.0.0.1:0".parse()?),
            relay_listen: Some(listen),
            ..Default::default()
        })
        .await?;
        let (plain, plain_dir) = node(NetworkConfig {
            bind: Some("127.0.0.1:0".parse()?),
            ..Default::default()
        })
        .await?;
        let result = async {
            let operator = &relaying.identity;
            relaying
                .install_membership(operator.sign_network_fixture(1, vec![operator.device_id()?])?)
                .await?;
            let member = operator.fixture_admin().device_id()?;
            let endpoint = LocalIdentity::generate().device_id()?;
            let other = LocalIdentity::generate().device_id()?;
            let granted = relaying.relay_grant(&member, &endpoint).await?;
            assert_eq!(granted["relay_url"], format!("http://{listen}/"));
            let token = granted["grant"].as_str().context("a grant")?;
            let hold = relaying.grant_admits(token, &endpoint).await;
            assert_eq!(
                hold,
                Some(Hold {
                    issuer: member.clone(),
                    max_bytes: GRANT_MAX_BYTES
                })
            );
            assert!(
                relaying.grant_admits(token, &other).await.is_none(),
                "only the named endpoint"
            );
            assert!(
                plain.grant_admits(token, &endpoint).await.is_none(),
                "only on this Node's relay"
            );
            // Connections the grants admitted, as the relay binds them.
            let connect_to = |node: &Runtime, endpoint: &str, hold: Option<Hold>| -> Result<_> {
                let usage = &node.volunteer.usage;
                let (front, _, guard) = usage.open_front();
                let request = iroh_relay::server::ClientRequest::new(
                    net::endpoint_id(endpoint)?,
                    iroh_relay::http::ProtocolVersion::V1,
                    axum::http::Request::builder()
                        .header(net::relay::FRONT_HEADER, front)
                        .body(())?
                        .into_parts()
                        .0,
                );
                ensure!(usage.bind_held(&request, hold), "bound");
                Ok(guard)
            };
            let connect = |endpoint: &str, hold| connect_to(&relaying, endpoint, hold);
            let _connected = connect(&endpoint, hold)?;
            assert_eq!(relaying.close_unheld_grants().await, 0, "the grant holds");
            let grant = RelayGrant::open(
                token,
                &relaying.identity.device_id()?,
                &endpoint,
                now_ms() as u64,
            )?;
            assert_eq!(grant.issuer, member);
            assert_eq!(grant.max_bytes, Some(GRANT_MAX_BYTES));
            assert_eq!(granted["expires_at_ms"], grant.expires_at_ms);
            let lasts = grant.expires_at_ms - granted["now_ms"].as_u64().context("now_ms")?;
            assert!(lasts <= GRANT_LIFETIME.as_millis() as u64 && lasts > 3_600_000);
            let lifetime = grant.expires_at_ms - now_ms() as u64;
            assert!(lifetime <= GRANT_LIFETIME.as_millis() as u64 && lifetime > 3_600_000);

            // A member's newer grants retire its oldest.
            let mut newer = Vec::new();
            for _ in 0..GRANTS_PER_MEMBER {
                let endpoint = LocalIdentity::generate().device_id()?;
                let granted = relaying.relay_grant(&member, &endpoint).await?;
                newer.push((
                    granted["grant"].as_str().context("a grant")?.to_owned(),
                    endpoint,
                ));
            }
            assert!(
                relaying.grant_admits(token, &endpoint).await.is_none(),
                "retired"
            );
            assert_eq!(
                relaying.close_unheld_grants().await,
                1,
                "the retired grant's connection closes"
            );
            for (token, endpoint) in &newer {
                assert!(relaying.grant_admits(token, endpoint).await.is_some());
            }
            // A device that is not a member, or no longer one, opens nothing, and a connection
            // its grant admitted closes.
            let stranger = LocalIdentity::generate().device_id()?;
            let granted = relaying.relay_grant(&stranger, &endpoint).await?;
            let token = granted["grant"].as_str().context("a grant")?;
            assert!(relaying.grant_admits(token, &endpoint).await.is_none());
            let other_endpoint = LocalIdentity::generate().device_id()?;
            let _stranger = connect(
                &other_endpoint,
                Some(Hold {
                    issuer: stranger.clone(),
                    max_bytes: GRANT_MAX_BYTES,
                }),
            )?;
            assert_eq!(relaying.close_unheld_grants().await, 2);
            // A Node whose membership cannot be read, here one with none installed, keeps the
            // connections of grants it still lists unexpired and closes the others.
            let expired = LocalIdentity::generate().device_id()?;
            plain.issue_grant(&stranger, &other_endpoint, GRANT_MAX_BYTES)?;
            plain
                .volunteer
                .grants
                .lock()
                .unwrap()
                .entry(stranger.clone())
                .or_default()
                .push_front((expired.clone(), now_ms() as u64 - 1));
            plain
                .volunteer
                .grants
                .lock()
                .unwrap()
                .insert("inactive".into(), [(expired.clone(), 0)].into());
            let held = || {
                Some(Hold {
                    issuer: stranger.clone(),
                    max_bytes: GRANT_MAX_BYTES,
                })
            };
            let _unread = connect_to(&plain, &other_endpoint, held())?;
            let _expired = connect_to(&plain, &expired, held())?;
            assert!(plain.membership_state().await.is_err());
            assert_eq!(plain.close_unheld_grants().await, 1, "only the expired one");
            {
                let grants = plain.volunteer.grants.lock().unwrap();
                assert!(!grants.contains_key("inactive"));
                assert_eq!(grants[&stranger].len(), 1);
                assert_eq!(grants[&stranger][0].0, other_endpoint);
            }

            assert!(relaying.relay_grant(&member, "not a device").await.is_err());
            let none = plain.relay_grant(&member, &endpoint).await?;
            assert!(none["now_ms"].is_u64());
            assert_eq!(
                none,
                json!({"relay_url":null,"grant":null,"expires_at_ms":null,"now_ms":none["now_ms"]})
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        for node in [&relaying, &plain] {
            node.stop_network().await;
            node.shutdown().await;
        }
        drop((relaying, plain));
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(plain_dir);
        result
    }

    /// B opens its relay; a mesh neighbor reaches it from outside before B announces it.
    /// Closing it withdraws the role, stops the relay and clears `config.json`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_volunteer_relay_is_announced_after_a_neighbor_reaches_it() -> Result<()> {
        let mesh = net::mesh::MeshConfig {
            enabled: true,
            network: format!("relay-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
            bootstrap: vec![],
            allow_private: true,
            advertise: vec![],
        };
        let config = |mesh| NetworkConfig {
            bind: Some("127.0.0.1:0".parse().unwrap()),
            mesh,
            ..Default::default()
        };
        let (a, dir_a) = node(config(mesh.clone())).await?;
        let a_bootstrap = format!(
            "vibeface://node/{}?addr=127.0.0.1:{}",
            a.identity.device_id()?,
            a.net()?.endpoint.bound_sockets()[0].port()
        );
        let (b, dir_b) = node(config(net::mesh::MeshConfig {
            bootstrap: vec![a_bootstrap],
            ..mesh
        }))
        .await?;
        let result = async {
            let off = b.relay_settings()?;
            assert_eq!(
                off,
                json!({"volunteer":false,"url":null,"listen":null,"rate":0,"max_clients":0,
                    "max_clients_per_ip":0,"status":"off","error":null})
            );
            let port = free_port()?;
            let listen = format!("127.0.0.1:{port}");
            // A URL no relay answers on is never announced.
            let dead = format!("http://127.0.0.1:{}", free_port()?);
            let unreachable = b
                .configure_relay(json!({"volunteer":true,"listen":listen,"url":dead}))
                .await?;
            assert_eq!(unreachable["listen"], listen, "listen comes back as given");
            assert_eq!(
                [
                    &unreachable["rate"],
                    &unreachable["max_clients"],
                    &unreachable["max_clients_per_ip"]
                ],
                [&json!(16384), &json!(128), &json!(8)]
            );
            until("the neighbor failed to reach the relay", || {
                b.relay_settings().is_ok_and(|settings| {
                    settings["status"] == "unreachable" && settings["error"].is_string()
                })
            })
            .await?;
            assert!(b.relay_role().is_none());
            assert!(
                b.mesh_roles()
                    .iter()
                    .all(|role| !matches!(role, Role::Relay { .. }))
            );

            let url = format!("http://127.0.0.1:{port}");
            let on = b
                .configure_relay(json!({"volunteer":true,"listen":listen,"url":url}))
                .await?;
            assert_eq!(on["volunteer"], true);
            assert_eq!(on["url"], format!("{url}/"));
            assert_eq!(on["rate"], 16384, "limits stay as they were");
            assert!(
                on["status"] == "checking" || on["status"] == "announced",
                "{on}"
            );
            let saved = crate::config::Config::load(&b.data_dir)?.network;
            assert!(saved.relay_open && saved.relay_listen == Some(listen.parse()?));
            until("a neighbor reached the relay", || {
                b.relay_settings()
                    .is_ok_and(|settings| settings["status"] == "announced")
            })
            .await?;
            let announced = format!("{url}/");
            assert!(b.mesh_roles().iter().any(|role| matches!(role,
                Role::Relay { url, access: RelayAccessKind::Open, rate: 16384, max_clients: 128, .. }
                    if *url == announced)));
            let b_id = b.identity.device_id()?;
            let a_mesh = a.net()?.mesh().context("A runs no mesh")?;
            until("A holds B's relay role", || {
                a_mesh.records().iter().any(|entry| {
                    entry.record.device_id == b_id
                        && entry
                            .record
                            .roles
                            .iter()
                            .any(|role| matches!(role, Role::Relay { .. }))
                })
            })
            .await?;

            // A grant B signed admits its device until it has used its bytes.
            let device = LocalIdentity::generate().device_id()?;
            let issuer = LocalIdentity::generate().device_id()?;
            let grant = |max_bytes| b.issue_grant(&issuer, &device, max_bytes).map(|(token, _)| token);
            assert!(b.held_grant(&grant(1)?, &device).is_some());
            assert!(b.held_grant(&grant(0)?, &device).is_none(), "used up");

            let closed = b
                .configure_relay(json!({"volunteer":false}))
                .await
                .context("disable B's announced volunteer relay")?;
            assert_eq!(closed, off);
            assert!(
                b.mesh_roles()
                    .iter()
                    .all(|role| !matches!(role, Role::Relay { .. }))
            );
            ensure!(
                b.relay.lock().await.is_none(),
                "disabling B left a relay server handle installed"
            );
            let connection = tokio::net::TcpStream::connect(("127.0.0.1", port)).await;
            ensure!(
                connection.is_err(),
                "B's relay listener still accepts connections after disable returned: \
                 endpoint={listen}, settings={closed}, connection={connection:?}"
            );
            let saved = crate::config::Config::load(&b.data_dir)?.network;
            assert!(!saved.relay_open && saved.relay_listen.is_none());

            // A port in use leaves the relay closed and says why.
            let occupied_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
            let taken = occupied_listener.local_addr()?.to_string();
            let refused = b
                .configure_relay(json!({"volunteer":true,"listen":taken,
                    "url":format!("http://{taken}")}))
                .await?;
            assert_eq!(refused["volunteer"], false);
            assert_eq!(refused["status"], "off");
            assert!(
                refused["error"]
                    .as_str()
                    .is_some_and(|error| error.contains("relay failed to start")),
                "{refused}"
            );
            drop(occupied_listener);
            Ok::<_, anyhow::Error>(())
        }
        .await;
        for node in [&a, &b] {
            node.stop_network().await;
            node.shutdown().await;
        }
        let runtimes = [Arc::downgrade(&a), Arc::downgrade(&b)];
        drop((a, b));
        let mut cleanup_errors = Vec::new();
        for (runtime, dir) in runtimes.into_iter().zip([dir_a, dir_b]) {
            if runtime.upgrade().is_some() {
                cleanup_errors.push(format!(
                    "relay fixture Runtime still owned: {}",
                    dir.display()
                ));
            } else if let Err(error) = std::fs::remove_dir_all(&dir) {
                cleanup_errors.push(format!("remove relay fixture {}: {error:#}", dir.display()));
            }
        }
        if cleanup_errors.is_empty() {
            result
        } else {
            let cleanup = format!(
                "relay fixture cleanup failed: {}",
                cleanup_errors.join("; ")
            );
            match result {
                Err(error) => Err(error.context(cleanup)),
                Ok(()) => bail!(cleanup),
            }
        }
    }

    /// Turning volunteering off removes what it set and leaves the operator's settings alone.
    #[test]
    fn volunteering_off_removes_only_what_volunteering_set() -> Result<()> {
        let open = NetworkConfig {
            relay_listen: Some("127.0.0.1:3340".parse()?),
            relay_url: Some("http://203.0.113.7:3340".into()),
            relay_open: true,
            relay_rate: NonZeroU32::new(DEFAULT_RATE),
            relay_max_clients: NonZeroUsize::new(DEFAULT_MAX_CLIENTS),
            relay_max_clients_per_ip: NonZeroUsize::new(DEFAULT_MAX_CLIENTS_PER_IP),
            ..Default::default()
        };
        open.validate()?;
        assert!(volunteering(&open));
        let mut closed = open.clone();
        close(&mut closed);
        closed.validate()?;
        assert!(!volunteering(&closed) && closed.own_relay()?.is_none());

        // The blocked devices stay, and so does the relay that refuses them.
        let blocked = crate::crypto::LocalIdentity::generate().device_id()?;
        let mut closed = NetworkConfig {
            relay_blocked: vec![blocked.clone()],
            ..open.clone()
        };
        close(&mut closed);
        closed.validate()?;
        assert!(!volunteering(&closed) && closed.relay_rate.is_none());
        assert_eq!(closed.relay_blocked, std::slice::from_ref(&blocked));
        assert_eq!(closed.relay_listen, open.relay_listen);
        assert_eq!(closed.own_relay()?, open.own_relay()?);

        // A relay that admits by operator token is not volunteering; off leaves it running.
        let operator = NetworkConfig {
            relay_listen: Some("127.0.0.1:3340".parse()?),
            relay_url: Some("http://203.0.113.7:3340".into()),
            relay_operator_token: Some("ab".repeat(32)),
            relay_blocked: vec![blocked],
            ..Default::default()
        };
        operator.validate()?;
        let mut closed = operator.clone();
        close(&mut closed);
        assert_eq!(
            serde_json::to_value(&closed)?,
            serde_json::to_value(&operator)?
        );
        Ok(())
    }
}
