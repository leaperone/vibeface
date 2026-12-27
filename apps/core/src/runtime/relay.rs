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

    pub(super) fn announced_url(&self) -> Option<String> {
        let state = self.state.lock().expect("relay state");
        (state.status == RelayStatus::Announced)
            .then(|| state.announced.clone())
            .flatten()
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
