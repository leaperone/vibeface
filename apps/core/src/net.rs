//! Node transport, typed address rendezvous, and an optional business relay on one iroh Endpoint.
//!
//! Every request is one QUIC bidirectional stream carrying length-prefixed JSON frames. The
//! remote `EndpointId` is the peer's `DeviceId`, proven by the QUIC TLS handshake.
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use futures_util::{FutureExt as _, StreamExt as _, stream::FuturesUnordered};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMap, RelayMode, RelayUrl, SecretKey, TransportAddr,
    address_lookup::{EndpointData, EndpointInfo, memory::MemoryLookup},
    endpoint::{
        BindOpts, Connection, PortmapperConfig, ReadExactError, RecvStream, SendStream, presets,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    num::{NonZeroU32, NonZeroUsize},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::{Duration, Instant, SystemTime},
};

use vibeface_secure::link::{Host, NodeLink};

pub fn http_origin(value: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(value)?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == "/",
        "URL must be an HTTP(S) origin without credentials, a path, query, or fragment"
    );
    Ok(url)
}
pub mod gateway;
mod lan;
pub mod mesh;
pub mod relay;

pub const SYNC: &[u8] = b"vibeface/sync/1";
pub const RPC: &[u8] = b"vibeface/rpc/1";
pub use vibeface_protocol::client_frame::ALPN as CLIENT;
pub const JOIN: &[u8] = b"vibeface/join/1";
/// An MCP HTTP/OAuth request forwarded through a gateway; the target alone validates credentials.
pub const MCP: &[u8] = b"vibeface/mcp/1";
pub const SERVICE: &[u8] = b"vibeface/service/1";
pub const ALPNS: [&[u8]; 6] = [SYNC, RPC, CLIENT, JOIN, SERVICE, MCP];
pub const DIAL_TIMEOUT: Duration = Duration::from_secs(10);
/// How often the Node compares the wall clock with the monotonic one.
const WAKE_CHECK: Duration = Duration::from_secs(5);
/// The monotonic clock stops while the computer sleeps; a wall clock this far ahead of it
/// means the Node just woke.
const WAKE_GAP: Duration = Duration::from_secs(10);
/// Address and relay updates that follow one change belong to it.
const CHANGE_SETTLE: Duration = Duration::from_secs(1);
const CHANGE_GAP: Duration = Duration::from_secs(5);
const MAX_FRAME: usize = 16 * 1024 * 1024;
const MAX_RELAYS: usize = 16;
const RELAY_TOKEN_DOMAIN: &[u8] = b"vibeface:relay:v1";

/// The authenticated peer returned a definite refusal. A timeout after sending is different.
#[derive(Debug)]
struct PeerRefusal(String);

impl std::fmt::Display for PeerRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for PeerRefusal {}

fn peer_failure(error: anyhow::Error) -> Value {
    let mut reply = serde_json::json!({ "error": crate::logging::scrub(&error.to_string()) });
    if error.is::<vibeface_protocol::OutcomeUnknown>()
        || matches!(
            error.downcast_ref::<crate::store::actor::StoreCallError>(),
            Some(crate::store::actor::StoreCallError::OutcomeUnknown)
        )
    {
        reply["code"] = Value::from(vibeface_protocol::OutcomeUnknown::CODE);
    }
    reply
}

fn check_peer_reply(reply: &Value) -> Result<()> {
    if let Some(message) = reply.get("error").and_then(Value::as_str) {
        if reply["code"] == vibeface_protocol::OutcomeUnknown::CODE {
            return Err(vibeface_protocol::OutcomeUnknown(message.to_owned()).into());
        }
        return Err(PeerRefusal(message.to_owned()).into());
    }
    Ok(())
}

pub(crate) fn after_peer_send(
    error: anyhow::Error,
    after_send: fn(anyhow::Error) -> anyhow::Error,
) -> anyhow::Error {
    if error.is::<PeerRefusal>() || error.is::<vibeface_protocol::OutcomeUnknown>() {
        error
    } else {
        after_send(error)
    }
}

/// A peer that was not reached in time or did not answer before the timeout. A request it may
/// have received is reconciled before it is sent again.
#[derive(Debug)]
pub struct Unanswered(String);

impl Unanswered {
    pub fn error(message: String) -> anyhow::Error {
        anyhow::Error::new(Self(message))
    }

    pub fn is(error: &anyhow::Error) -> bool {
        error.downcast_ref::<Self>().is_some()
    }
}

impl std::fmt::Display for Unanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unanswered {}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkConfig {
    /// UDP address of the iroh endpoint; defaults to all interfaces on the `listen` port.
    #[serde(default)]
    pub bind: Option<SocketAddr>,
    /// Extra iroh relays besides the ones the personal network's Nodes run.
    #[serde(default)]
    pub relays: Vec<Relay>,
    /// Run an iroh relay on this address.
    #[serde(default)]
    pub relay_listen: Option<SocketAddr>,
    /// The relay's URL as other Nodes reach it; defaults to `http://<relay_listen>`.
    #[serde(default)]
    pub relay_url: Option<String>,
    /// A token that admits devices outside the personal network to the relay.
    #[serde(default)]
    pub relay_operator_token: Option<String>,
    /// The relay admits any device, within `relay_rate` and `relay_max_clients`.
    #[serde(default)]
    pub relay_open: bool,
    /// Bytes a second the relay reads from each connection; unlimited when unset.
    #[serde(default)]
    pub relay_rate: Option<NonZeroU32>,
    /// Connections from outside the personal network the relay holds at once; unlimited when
    /// unset.
    #[serde(default)]
    pub relay_max_clients: Option<NonZeroUsize>,
    /// Connections the relay takes from one client address; unlimited when unset.
    #[serde(default)]
    pub relay_max_clients_per_ip: Option<NonZeroUsize>,
    /// Device IDs the relay refuses.
    #[serde(default)]
    pub relay_blocked: Vec<String>,
    /// Outbound gateway URL for persistent NAT-friendly attach (`Some("")` disables; `None` uses
    /// the official public gateway when the public mesh is enabled and this Node is not itself a
    /// public forwarding gateway).
    #[serde(default)]
    pub gateway: Option<String>,
    #[serde(default)]
    pub mesh: mesh::MeshConfig,
}

impl NetworkConfig {
    /// Returns the normalized outbound gateway origin, or `None` when disabled.
    pub fn effective_gateway(&self, forwarding_any: bool) -> Option<String> {
        match self.gateway.as_deref() {
            Some(url) => {
                let trimmed = url.trim();
                if trimmed.is_empty() {
                    return None;
                }
                http_origin(trimmed)
                    .ok()
                    .map(|u| u.origin().ascii_serialization())
            }
            None if self.mesh.enabled
                && self.mesh.network == mesh::DEFAULT_NETWORK
                && !forwarding_any =>
            {
                mesh::default_gateway()
                    .ok()
                    .and_then(|url| http_origin(&url).ok())
                    .map(|u| u.origin().ascii_serialization())
            }
            None => None,
        }
    }
}

/// A relay this Node uses, with the token it requires of devices outside its personal network.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Relay {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PathKind {
    Direct,
    Relay,
}

/// What happened to the connections this Node dialed to one peer since it started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkCounts {
    pub path_changes: u32,
    pub disconnects: u32,
    /// SYNC connections dialed after the first one.
    pub redials: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeSource {
    /// The endpoint's direct addresses changed.
    Addresses,
    /// The endpoint's home relay changed or went away.
    HomeRelay,
    /// The computer woke from sleep.
    Wake,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkChange {
    pub at_ms: i64,
    pub source: ChangeSource,
}

/// A home relay and whether the endpoint is connected to it now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeRelay {
    pub url: String,
    pub connected: bool,
}

fn redialed_on_change(alpn: &[u8]) -> bool {
    alpn == SYNC || alpn == RPC
}

/// What identifies the networks this computer is on: its interface addresses, without
/// loopback and link-local ones, IPv6 by /64 prefix so a rotating temporary address is no
/// change. Reflexive and mapped addresses are not here: they shift with the NAT, not with the
/// computer's networks.
fn local_networks(addrs: impl IntoIterator<Item = IpAddr>) -> std::collections::BTreeSet<IpAddr> {
    addrs
        .into_iter()
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
        .filter_map(|ip| match ip {
            IpAddr::V4(v4) => (!v4.is_link_local()).then_some(ip),
            IpAddr::V6(v6) => (!v6.is_unicast_link_local())
                .then(|| IpAddr::V6(Ipv6Addr::from(v6.to_bits() & !((1u128 << 64) - 1)))),
        })
        .collect()
}

/// A network this computer is on through one interface. Two networks that hand out the same
/// address still differ by their gateway.
#[derive(Clone, Debug, Default)]
struct Route {
    interface: String,
    /// Without IPv6 link-local routers, which come and go with router advertisements.
    gateway: std::collections::BTreeSet<IpAddr>,
    /// The gateway's MAC once resolved. It resolves some time after the gateway's address, so
    /// it only tells networks apart when both sides know it.
    mac: Option<netdev::MacAddr>,
    networks: std::collections::BTreeSet<IpAddr>,
    /// Has a gateway, link-local ones included: an IPv6-only network's router is often only
    /// link-local.
    routed: bool,
}

impl Route {
    fn of(
        interface: String,
        gateway: Option<&netdev::NetworkDevice>,
        addrs: impl IntoIterator<Item = IpAddr>,
    ) -> Self {
        let routed =
            gateway.is_some_and(|device| !device.ipv4.is_empty() || !device.ipv6.is_empty());
        let (gateway, mac) = gateway.map_or_else(Default::default, |device| {
            let v4 = device.ipv4.iter().copied().map(IpAddr::V4);
            let v6 = device.ipv6.iter().copied();
            let ips = v4
                .chain(v6.filter(|ip| !ip.is_unicast_link_local()).map(IpAddr::V6))
                .collect();
            let mac = (device.mac_addr != netdev::MacAddr::zero()).then_some(device.mac_addr);
            (ips, mac)
        });
        Self {
            interface,
            gateway,
            mac,
            networks: local_networks(addrs),
            routed,
        }
    }

    fn from_interface(interface: &netdev::Interface) -> Self {
        let v4 = interface.ipv4.iter().map(|net| IpAddr::V4(net.addr()));
        let v6 = interface.ipv6.iter().map(|net| IpAddr::V6(net.addr()));
        Self::of(
            interface.name.clone(),
            interface.gateway.as_ref(),
            v4.chain(v6),
        )
    }

    fn same(&self, other: &Self) -> bool {
        self.interface == other.interface
            && self.gateway == other.gateway
            && self.networks == other.networks
            && match (self.mac, other.mac) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            }
    }

    /// Keeps the MAC `previous` knew for the same gateway while this one's is unresolved, so a
    /// router swapped behind the same address shows once its MAC resolves.
    fn remember(&mut self, previous: &Self) {
        if self.mac.is_none()
            && self.interface == previous.interface
            && self.gateway == previous.gateway
        {
            self.mac = previous.mac;
        }
    }
}

/// Interfaces virtual by kind, for systems such as Windows whose interface names are GUIDs.
fn virtual_kind(interface: &netdev::Interface) -> bool {
    use netdev::interface::types::InterfaceType as Kind;
    const DESCRIPTIONS: &[&str] = &[
        "tap-windows",
        "wintun",
        "wireguard",
        "openvpn",
        "tailscale",
        "zerotier",
        "vpn",
    ];
    let described = [&interface.description, &interface.friendly_name]
        .into_iter()
        .flatten()
        .map(|text| text.to_lowercase())
        .any(|text| DESCRIPTIONS.iter().any(|known| text.contains(known)));
    described
        || interface.is_point_to_point()
        || matches!(
            interface.if_type,
            Kind::Loopback
                | Kind::Ppp
                | Kind::Slip
                | Kind::ProprietaryVirtual
                | Kind::Tunnel
                | Kind::Bridge
                | Kind::PeerToPeerWireless
        )
}

/// Interfaces that are virtual or tunnels: their coming and going does not move this computer,
/// and a full-tunnel VPN pins the default route to one of them.
fn virtual_interface(name: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "lo",
        "docker",
        "br-",
        "bridge",
        "virbr",
        "veth",
        "vmnet",
        "vboxnet",
        "utun",
        "tun",
        "tap",
        "wg",
        "tailscale",
        "zt",
        "ipsec",
        "ppp",
        "gif",
        "stf",
        "awdl",
        "llw",
        "anpi",
    ];
    PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

/// The default route plus every physical interface that has a gateway. A full-tunnel VPN keeps
/// the default route on its tunnel while Wi-Fi or Ethernet underneath changes, so those count
/// too; container and VM bridges do not.
#[derive(Clone, Debug, Default)]
struct Networks {
    default: Route,
    physical: Vec<Route>,
}

impl Networks {
    fn of(default: Route, interfaces: impl IntoIterator<Item = Route>) -> Self {
        let mut physical: Vec<Route> = interfaces
            .into_iter()
            .filter(|route| route.routed && !virtual_interface(&route.interface))
            .collect();
        physical.sort_by(|a, b| a.interface.cmp(&b.interface));
        Self { default, physical }
    }

    fn current() -> Self {
        let default = netdev::get_default_interface()
            .map(|interface| Route::from_interface(&interface))
            .unwrap_or_default();
        let interfaces = netdev::get_interfaces()
            .into_iter()
            .filter(|interface| {
                interface.is_up() && !interface.is_loopback() && !virtual_kind(interface)
            })
            .map(|interface| Route::from_interface(&interface));
        Self::of(default, interfaces)
    }

    fn same(&self, other: &Self) -> bool {
        self.default.same(&other.default)
            && self.physical.len() == other.physical.len()
            && self
                .physical
                .iter()
                .zip(&other.physical)
                .all(|(a, b)| a.same(b))
    }

    fn remember(&mut self, previous: &Self) {
        self.default.remember(&previous.default);
        for route in &mut self.physical {
            if let Some(previous) = previous
                .physical
                .iter()
                .find(|previous| previous.interface == route.interface)
            {
                route.remember(previous);
            }
        }
    }
}

/// Whether a wall clock that moved `wall` while the monotonic clock moved `monotonic` slept.
fn slept(wall: Duration, monotonic: Duration) -> bool {
    wall.saturating_sub(monotonic) > WAKE_GAP
}

#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum SelectedPath {
    Direct,
    Relay { url: String },
}

/// Snapshots the path currently selected for application data on this connection.
pub(crate) fn selected_path(connection: &Connection) -> Option<SelectedPath> {
    selected_link(connection).map(|(path, _)| path)
}

/// The selected path of this connection and its round-trip time in milliseconds.
pub(crate) fn selected_link(connection: &Connection) -> Option<(SelectedPath, u32)> {
    if connection.close_reason().is_some() {
        return None;
    }
    let paths = connection.paths();
    let selected = paths.iter().find(|path| path.is_selected())?;
    let path = match selected.remote_addr() {
        TransportAddr::Ip(_) => SelectedPath::Direct,
        TransportAddr::Relay(url) if matches!(url.scheme(), "http" | "https") => {
            // Iroh uses its fixed relay route at this origin. Do not publish URL credentials.
            SelectedPath::Relay {
                url: url.origin().ascii_serialization(),
            }
        }
        _ => return None,
    };
    let rtt = u32::try_from(selected.rtt().as_millis()).unwrap_or(u32::MAX);
    Some((path, rtt))
}

fn selected_addr(connection: &Connection) -> Option<TransportAddr> {
    connection
        .paths()
        .iter()
        .find(|path| path.is_selected())
        .map(|path| path.remote_addr().clone())
}

/// Waits on `watcher` and the clocks until the Net is gone. A change waits a moment for the
/// updates that follow it, and changes the watcher reports come at most every few seconds.
/// Only the default route and physical interfaces count as addresses: the endpoint's reflexive ones flap on a public
/// host and would cut sessions every few seconds.
async fn watch_network(net: Weak<Net>, mut watcher: impl iroh::Watcher<Value = EndpointAddr>) {
    let relays =
        |addr: &EndpointAddr| -> HashSet<RelayUrl> { addr.relay_urls().cloned().collect() };
    let mut seen = (Networks::current(), relays(&watcher.get()));
    let mut tick = tokio::time::interval(WAKE_CHECK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut clocks = (SystemTime::now(), Instant::now());
    let mut pending: Option<(ChangeSource, tokio::time::Instant)> = None;
    let mut fired: Option<tokio::time::Instant> = None;
    loop {
        let due = pending.map(|(_, at)| at);
        let source = tokio::select! {
            updated = watcher.updated() => {
                let Ok(addr) = updated else { return };
                let mut next = (Networks::current(), relays(&addr));
                next.0.remember(&seen.0);
                let source = if !next.0.same(&seen.0) {
                    tracing::info!(event = "net.addresses", networks = ?next.0, "this Node's network changed");
                    Some(ChangeSource::Addresses)
                } else if next.1 != seen.1 && !seen.1.is_empty() {
                    Some(ChangeSource::HomeRelay)
                } else {
                    None
                };
                seen = next;
                if let Some(source) = source
                    && pending.is_none()
                {
                    pending = Some((source, change_due(fired, tokio::time::Instant::now())));
                }
                None
            }
            _ = tokio::time::sleep_until(due.unwrap_or_else(tokio::time::Instant::now)), if due.is_some() => {
                pending.take().map(|(source, _)| source)
            }
            _ = tick.tick() => {
                let now = (SystemTime::now(), Instant::now());
                let wall = now.0.duration_since(clocks.0).unwrap_or_default();
                let woke = slept(wall, now.1 - clocks.1);
                clocks = now;
                // A wake reconnects everything, so a change still waiting is part of it.
                woke.then(|| {
                    pending = None;
                    ChangeSource::Wake
                })
            }
        };
        let Some(source) = source else { continue };
        let Some(net) = net.upgrade() else { return };
        if net.endpoint.is_closed() {
            return;
        }
        net.network_changed(source).await;
        fired = Some(tokio::time::Instant::now());
    }
}

/// When a change seen at `now` is handled: after it settles, and no sooner than `CHANGE_GAP`
/// after the last round, wake included, so a network that comes up after a wake still counts.
fn change_due(
    fired: Option<tokio::time::Instant>,
    now: tokio::time::Instant,
) -> tokio::time::Instant {
    let settle = now + CHANGE_SETTLE;
    fired.map_or(settle, |fired| settle.max(fired + CHANGE_GAP))
}

/// A relay token file holds 64 hex characters.
pub fn read_token_file(path: &std::path::Path) -> Result<String> {
    let token = std::fs::read_to_string(path).context("the relay token file is unreadable")?;
    let token = token.trim();
    valid_token(token)?;
    Ok(token.to_owned())
}

fn valid_token(token: &str) -> Result<()> {
    ensure!(
        token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()),
        "a relay token is 64 hex characters"
    );
    Ok(())
}

/// Compares in time independent of where the inputs differ.
pub fn same_token(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0, |acc, (x, y)| acc | (x ^ y))
            == 0
}
impl NetworkConfig {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.relays.len() <= MAX_RELAYS, "too many relays");
        self.mesh.validate()?;
        let mut urls = HashSet::new();
        for relay in &self.relays {
            ensure!(
                urls.insert(relay_url(&relay.url)?),
                "a relay is listed once"
            );
            if let Some(token) = &relay.token {
                valid_token(token)?;
            }
        }
        if let Some(url) = &self.relay_url {
            relay_url(url)?;
        }
        if let Some(url) = self
            .gateway
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
        {
            let parsed = http_origin(url).context("network.gateway must be an HTTP(S) origin")?;
            ensure!(
                parsed.scheme() == "https" || self.mesh.allow_private,
                "network.gateway must use HTTPS unless network.mesh.allow_private is true"
            );
        }
        ensure!(
            self.relay_listen.is_some()
                || (self.relay_url.is_none()
                    && self.relay_operator_token.is_none()
                    && !self.relay_open
                    && self.relay_rate.is_none()
                    && self.relay_max_clients.is_none()
                    && self.relay_max_clients_per_ip.is_none()
                    && self.relay_blocked.is_empty()),
            "relay_url and the relay's admission and limits require relay_listen"
        );
        // Anyone may connect to an open relay, so it is bounded.
        ensure!(
            !self.relay_open
                || (self.relay_operator_token.is_none()
                    && self.relay_rate.is_some()
                    && self.relay_max_clients.is_some()),
            "an open relay takes no operator token and needs relay_rate and relay_max_clients"
        );
        if let Some(token) = &self.relay_operator_token {
            valid_token(token)?;
        }
        for device in &self.relay_blocked {
            vibeface_secure::validate_device_id(device)?;
        }
        if let Some(listen) = self.relay_listen {
            ensure!(
                self.relay_url.is_some() || !listen.ip().is_unspecified(),
                "a relay on all interfaces needs relay_url"
            );
        }
        Ok(())
    }
    /// The URL other Nodes use for this Node's relay.
    pub fn own_relay(&self) -> Result<Option<RelayUrl>> {
        match (&self.relay_url, self.relay_listen) {
            (Some(url), _) => relay_url(url).map(Some),
            (None, Some(listen)) => relay_url(&format!("http://{listen}")).map(Some),
            (None, None) => Ok(None),
        }
    }
}

pub fn relay_url(value: &str) -> Result<RelayUrl> {
    let url = reqwest::Url::parse(value).context("invalid relay URL")?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "relay URL must be an HTTP(S) URL without credentials"
    );
    value
        .parse()
        .map_err(|error| anyhow!("invalid relay URL: {error}"))
}

/// A joiner's relay credential: only someone holding the invite can derive it.
pub fn relay_token(invite_hash: &str) -> String {
    use sha2::Digest as _;
    let mut hasher = sha2::Sha256::new();
    hasher.update(RELAY_TOKEN_DOMAIN);
    hasher.update(invite_hash.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn endpoint_id(device_id: &str) -> Result<EndpointId> {
    vibeface_secure::validate_device_id(device_id)?;
    let bytes: [u8; 32] = hex::decode(device_id)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .context("invalid device ID")?;
    EndpointId::from_bytes(&bytes).map_err(|error| anyhow!("invalid device ID: {error}"))
}

pub fn device_id(id: &EndpointId) -> String {
    hex::encode(id.as_bytes())
}

/// Where `link` says its Node is, its DNS names resolved now; a name that does not resolve is
/// left out.
pub async fn link_addr(link: &NodeLink) -> Result<EndpointAddr> {
    let mut dns = HashMap::new();
    refresh_dns(link, &mut dns).await;
    link_hints(link, &dns)
}

// Each cache belongs to one unchanged link. Keep the last good answer per name on DNS failure.
async fn refresh_dns(link: &NodeLink, dns: &mut HashMap<usize, Vec<SocketAddr>>) {
    for (index, addr) in link.addrs.iter().enumerate() {
        let Host::Name(name) = &addr.host else {
            continue;
        };
        match tokio::net::lookup_host((name.as_str(), addr.port)).await {
            Ok(found) => {
                let next: Vec<_> = found.take(8).collect();
                if !next.is_empty() {
                    dns.insert(index, next);
                }
            }
            Err(error) => tracing::debug!(event = "net.link_unresolved", %name, %error),
        }
    }
}

fn link_hints(link: &NodeLink, dns: &HashMap<usize, Vec<SocketAddr>>) -> Result<EndpointAddr> {
    let mut addrs = Vec::new();
    for (index, addr) in link.addrs.iter().enumerate() {
        match &addr.host {
            Host::Ip(ip) => addrs.push(TransportAddr::Ip(SocketAddr::new(*ip, addr.port))),
            Host::Name(_) => addrs.extend(
                dns.get(&index)
                    .into_iter()
                    .flatten()
                    .copied()
                    .map(TransportAddr::Ip),
            ),
        }
    }
    if let Some(relay) = &link.relay {
        addrs.push(TransportAddr::Relay(relay_url(relay)?));
    }
    Ok(EndpointAddr::from_parts(
        endpoint_id(&link.device_id())?,
        addrs,
    ))
}

/// A Node's signed statement of where it can be reached, exchanged only inside the network.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AddressRecord {
    pub version: u8,
    pub network_id: String,
    pub device_id: String,
    pub seq: u64,
    pub endpoint: EndpointAddr,
    pub gateway_url: Option<String>,
    /// The relay this Node runs, which members may make their home relay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<String>,
}

/// `payload` is the record's JSON text exactly as signed, so browsers verify the same bytes.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SignedAddress {
    pub payload: String,
    pub signature: String,
}

pub const ADDRESS_DOMAIN: &str = "address";

impl SignedAddress {
    /// The record, if `device_id` signed it for `network_id`; membership is the caller's check.
    pub fn open(&self, network_id: &str) -> Result<AddressRecord> {
        ensure!(self.payload.len() <= 8192, "address record too large");
        let record: AddressRecord = serde_json::from_str(&self.payload)?;
        vibeface_secure::membership::validate_hash(&record.network_id)?;
        ensure!(
            record.version == 1 && record.network_id == network_id,
            "address record belongs to another network"
        );
        ensure!(
            record.endpoint.id == endpoint_id(&record.device_id)?,
            "address record names another endpoint"
        );
        if let Some(url) = &record.gateway_url {
            http_origin(url)?;
        }
        vibeface_secure::verify(
            &record.device_id,
            ADDRESS_DOMAIN,
            self.payload.as_bytes(),
            &self.signature,
        )?;
        Ok(record)
    }
}

const MAX_MEMBER_RELAYS: usize = 64;

#[derive(Default)]
struct RelaySet {
    /// Relays configured at startup or explicitly inserted via `insert_relay`.
    configured: HashSet<RelayUrl>,
    /// Volunteer relays advertised by member Nodes, keyed by member `EndpointId` with LRU sequence.
    members: HashMap<EndpointId, (RelayUrl, u64)>,
    next_seq: u64,
}

impl RelaySet {
    fn from_configured(configured: HashSet<RelayUrl>) -> Self {
        Self {
            configured,
            members: HashMap::new(),
            next_seq: 0,
        }
    }

    fn contains(&self, url: &RelayUrl) -> bool {
        self.configured.contains(url) || self.members.values().any(|(known, _)| known == url)
    }

    #[cfg(test)]
    fn iter(&self) -> impl Iterator<Item = &RelayUrl> {
        self.configured
            .iter()
            .chain(self.members.values().map(|(url, _)| url))
    }

    fn touch_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.wrapping_add(1);
        self.next_seq
    }
}

type ConnectionKey = (EndpointId, &'static [u8]);
type ConnectionCache = Arc<Mutex<HashMap<ConnectionKey, Connection>>>;
type DialInFlight = Arc<Mutex<HashMap<ConnectionKey, Arc<tokio::sync::Notify>>>>;

struct DialGuard {
    dialing: DialInFlight,
    key: ConnectionKey,
    notify: Arc<tokio::sync::Notify>,
}

impl Drop for DialGuard {
    fn drop(&mut self) {
        let mut dialing = self.dialing.lock().expect("connection dialing");
        if dialing
            .get(&self.key)
            .is_some_and(|current| Arc::ptr_eq(current, &self.notify))
        {
            dialing.remove(&self.key);
        }
        drop(dialing);
        self.notify.notify_waiters();
    }
}

#[derive(Default)]
struct AddressBook {
    memory: MemoryLookup,
    // Save the independent member record only while a bootstrap link overlays it.
    overlaid: Mutex<HashMap<EndpointId, Option<EndpointData>>>,
}

impl AddressBook {
    fn get_endpoint_info(&self, id: EndpointId) -> Option<EndpointInfo> {
        self.memory.get_endpoint_info(id)
    }

    fn learn(&self, addr: EndpointAddr) {
        let mut overlaid = self.overlaid.lock().expect("address book");
        overlaid.remove(&addr.id);
        self.memory.set_endpoint_info(addr);
    }

    fn forget(&self, id: EndpointId) {
        let mut overlaid = self.overlaid.lock().expect("address book");
        overlaid.remove(&id);
        self.memory.remove_endpoint_info(id);
    }

    fn retain_bootstrap(&self, keep: impl Fn(EndpointId) -> bool) {
        self.overlaid
            .lock()
            .expect("address book")
            .retain(|&id, member| {
                if keep(id) {
                    return true;
                }
                if let Some(data) = member.take() {
                    self.memory
                        .set_endpoint_info(EndpointInfo::from_parts(id, data));
                } else {
                    self.memory.remove_endpoint_info(id);
                }
                false
            });
    }

    fn publish_bootstrap(&self, peers: Vec<EndpointAddr>) -> Vec<EndpointId> {
        let mut overlaid = self.overlaid.lock().expect("address book");
        let mut ids = Vec::with_capacity(peers.len());
        for addr in peers {
            ids.push(addr.id);
            if addr.addrs.is_empty() {
                continue;
            }
            let member = overlaid
                .entry(addr.id)
                .or_insert_with(|| self.memory.get_endpoint_info(addr.id).map(|info| info.data));
            let mut data = member.clone().unwrap_or_default();
            data.add_addrs(addr.addrs);
            self.memory
                .set_endpoint_info(EndpointInfo::from_parts(addr.id, data));
        }
        ids
    }
}

pub struct Net {
    pub endpoint: Endpoint,
    lookup: Arc<AddressBook>,
    lan: OnceLock<lan::Lan>,
    mesh: tokio::sync::OnceCell<Arc<mesh::Mesh>>,
    /// Relays configured, run here or by member Nodes, which stay in the relay map.
    relays: Arc<tokio::sync::Mutex<RelaySet>>,
    /// The bootstrap nodes' relays, which stay in the relay map while they are bootstrap nodes.
    bootstrap: tokio::sync::Mutex<HashSet<RelayUrl>>,
    /// Open relays the mesh announces, adopted while they rank among the best.
    adopted: tokio::sync::Mutex<HashSet<RelayUrl>>,
    connections: ConnectionCache,
    dialing: DialInFlight,
    /// Path switches and closed connections per peer since this process started.
    links: Arc<Mutex<HashMap<EndpointId, LinkCounts>>>,
    /// `network.mesh.advertise`, listed first in the node link.
    advertise: Vec<SocketAddr>,
    changes: tokio::sync::watch::Sender<Option<NetworkChange>>,
}
impl std::fmt::Debug for Net {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Net")
    }
}

/// `advertise`, then the `found` addresses not among them.
fn advertised_first(advertise: &[SocketAddr], found: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let mut addrs = advertise.to_vec();
    addrs.extend(
        found
            .into_iter()
            .filter(|address| !advertise.contains(address)),
    );
    addrs
}

/// Relay configurations by URL. The first configuration of a URL stays unless it carried no
/// credential, so a bare copy of an authenticated relay never strips its token.
fn merge_relays(relays: Vec<(RelayUrl, Option<String>)>) -> Vec<(RelayUrl, Option<String>)> {
    let mut merged: Vec<(RelayUrl, Option<String>)> = Vec::new();
    for (url, token) in relays {
        match merged.iter_mut().find(|(known, _)| *known == url) {
            Some((_, existing)) => {
                if existing.is_none() {
                    *existing = token;
                }
            }
            None => merged.push((url, token)),
        }
    }
    merged
}

impl Net {
    /// Binds the endpoint. Addresses stay in tickets and the personal network until the mesh
    /// starts.
    pub async fn bind(
        secret_key_hex: &str,
        config: &NetworkConfig,
        listen_port: u16,
        relays: Vec<(RelayUrl, Option<String>)>,
    ) -> Result<Self> {
        let identity = crate::crypto::LocalIdentity {
            secret_key_hex: secret_key_hex.to_owned(),
        };
        let seed = identity.seed()?;
        let map = RelayMap::empty();
        let mut urls: Vec<(RelayUrl, Option<String>)> = relays;
        for relay in &config.relays {
            urls.push((relay_url(&relay.url)?, relay.token.clone()));
        }
        if let Some(own) = config.own_relay()? {
            urls.push((own, None));
        }
        let mut known = HashSet::new();
        for (url, token) in merge_relays(urls) {
            known.insert(url.clone());
            map.insert(url.clone(), Arc::new(relay_config(url, token)));
        }
        let known = Arc::new(tokio::sync::Mutex::new(RelaySet::from_configured(known)));
        let lookup = Arc::new(AddressBook::default());
        let mut builder = Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::from_bytes(&seed))
            .alpns(ALPNS.iter().map(|alpn| alpn.to_vec()).collect())
            .relay_mode(RelayMode::Custom(map))
            .address_lookup(lookup.memory.clone());
        // iroh starts with wildcard sockets on random ports; replace them so a configured
        // address is the only one, and the default uses the listen port.
        builder = builder.clear_ip_transports();
        // A router mapping would publish an address the user did not configure.
        if config.bind.is_some() {
            builder = builder.portmapper_config(PortmapperConfig::Disabled);
        }
        let invalid = |error| anyhow!("invalid QUIC bind address: {error}");
        builder = match config.bind {
            Some(bind) => builder.bind_addr(bind).map_err(invalid)?,
            None => builder
                .bind_addr(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), listen_port))
                .map_err(invalid)?
                .bind_addr_with_opts(
                    SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), listen_port),
                    BindOpts::default().set_is_required(false),
                )
                .map_err(invalid)?,
        };
        let endpoint = builder
            .bind()
            .await
            .context("QUIC endpoint failed to start")?;
        Ok(Self {
            endpoint,
            lookup,
            lan: OnceLock::new(),
            mesh: tokio::sync::OnceCell::new(),
            relays: known,
            bootstrap: Default::default(),
            adopted: Default::default(),
            connections: Arc::new(Mutex::new(HashMap::new())),
            dialing: Arc::new(Mutex::new(HashMap::new())),
            links: Default::default(),
            advertise: config.mesh.advertise.clone(),
            changes: tokio::sync::watch::Sender::new(None),
        })
    }

    pub fn addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    /// This Node's node link: advertised addresses first, then public, local and loopback ones,
    /// at most four, and its home relay.
    pub fn share_link(&self) -> Result<NodeLink> {
        let addr = self.endpoint.addr();
        let mut addrs: Vec<SocketAddr> = addr
            .ip_addrs()
            .copied()
            .filter(|address| !matches!(address.ip(), IpAddr::V6(ip) if ip.is_unicast_link_local()))
            .collect();
        addrs.sort_by_key(|address| {
            (
                address.ip().is_loopback(),
                !crate::fetch::public(address.ip()),
            )
        });
        let mut addrs = advertised_first(&self.advertise, addrs);
        addrs.truncate(vibeface_secure::link::MAX_ADDRS);
        Ok(NodeLink::new(
            &device_id(&self.endpoint.id()),
            addrs.into_iter().map(Into::into).collect(),
            addr.relay_urls().next().map(ToString::to_string),
        )?)
    }

    /// Remembers where a peer is. Its relays are dialed as given, not added to the relay map:
    /// a peer's home relay may be one that refuses this Node, and it could become home here.
    pub async fn learn(&self, addr: &EndpointAddr) {
        if addr.id != self.endpoint.id() {
            self.lookup.learn(addr.clone());
        }
    }

    /// Learns a member Node's record and updates the volunteer relay it runs, removing any
    /// superseded or evicted member relay URL from the endpoint once no member/config uses it.
    pub async fn learn_member(&self, record: &AddressRecord) {
        self.learn(&record.endpoint).await;
        let member_id = record.endpoint.id;
        let next_url = record.relay.as_deref().and_then(|url| relay_url(url).ok());
        let mut relays = self.relays.lock().await;
        let mut bootstrap = self.bootstrap.lock().await;
        let mut adopted = self.adopted.lock().await;

        let mut to_remove = Vec::new();
        let mut to_insert = None;

        let prev_url = relays.members.get(&member_id).map(|(url, _)| url.clone());
        match next_url {
            Some(url) => {
                let already_known = relays.contains(&url);
                let seq = relays.touch_seq();
                relays.members.insert(member_id, (url.clone(), seq));
                let was_dynamic = bootstrap.remove(&url) | adopted.remove(&url);
                if !already_known && !was_dynamic {
                    to_insert = Some(url.clone());
                }
                if let Some(old) = prev_url
                    && old != url
                {
                    to_remove.push(old);
                }
                while relays.members.len() > MAX_MEMBER_RELAYS {
                    let Some(victim) = relays
                        .members
                        .iter()
                        .filter(|(id, _)| **id != member_id)
                        .min_by_key(|(_, (_, seq))| *seq)
                        .map(|(id, _)| *id)
                    else {
                        break;
                    };
                    if let Some((evicted_url, _)) = relays.members.remove(&victim) {
                        to_remove.push(evicted_url);
                    }
                }
            }
            None => {
                if let Some((old, _)) = relays.members.remove(&member_id) {
                    to_remove.push(old);
                }
            }
        }

        if let Some(url) = to_insert {
            self.endpoint
                .insert_relay(url.clone(), Arc::new(relay_config(url, None)))
                .await;
        }
        for url in to_remove {
            if !relays.contains(&url) && !bootstrap.contains(&url) && !adopted.contains(&url) {
                self.endpoint.remove_relay(&url).await;
            }
        }
    }

    #[cfg(test)]
    pub async fn knows_relay(&self, url: &RelayUrl) -> bool {
        self.relays.lock().await.contains(url)
            || self.bootstrap.lock().await.contains(url)
            || self.adopted.lock().await.contains(url)
    }

    /// Adds `url` with `token`. iroh reads a relay's credential when it first connects to the
    /// relay, so this comes before the first dial through it.
    pub async fn insert_relay(&self, url: RelayUrl, token: Option<String>) {
        let mut relays = self.relays.lock().await;
        relays.configured.insert(url.clone());
        self.bootstrap.lock().await.remove(&url);
        self.adopted.lock().await.remove(&url);
        self.endpoint
            .insert_relay(url.clone(), Arc::new(relay_config(url, token)))
            .await;
    }

    pub async fn remove_relay(&self, url: &RelayUrl) {
        let mut relays = self.relays.lock().await;
        let bootstrap = self.bootstrap.lock().await;
        let adopted = self.adopted.lock().await;
        relays.configured.remove(url);
        if !relays.contains(url) && !bootstrap.contains(url) && !adopted.contains(url) {
            self.endpoint.remove_relay(url).await;
        }
    }

    /// Makes `urls` the bootstrap nodes' relays: new ones join the relay map and stay there
    /// whatever the ranking, and the rest leave it, apart from relays kept for another reason.
    pub async fn set_bootstrap_relays(&self, urls: Vec<RelayUrl>) {
        let pinned = self.relays.lock().await;
        let mut bootstrap = self.bootstrap.lock().await;
        let mut adopted = self.adopted.lock().await;
        let next: HashSet<RelayUrl> = urls
            .into_iter()
            .filter(|url| !pinned.contains(url))
            .collect();
        for url in bootstrap.difference(&next) {
            self.endpoint.remove_relay(url).await;
        }
        for url in next.difference(&bootstrap) {
            if !adopted.remove(url) {
                self.endpoint
                    .insert_relay(url.clone(), Arc::new(relay_config(url.clone(), None)))
                    .await;
            }
        }
        *bootstrap = next;
    }

    /// Makes `urls` the adopted relays: new ones join the relay map and the rest leave it,
    /// apart from relays kept for another reason.
    pub async fn set_adopted(&self, urls: Vec<RelayUrl>) {
        let pinned = self.relays.lock().await;
        let bootstrap = self.bootstrap.lock().await;
        let mut adopted = self.adopted.lock().await;
        let next: HashSet<RelayUrl> = urls
            .into_iter()
            .filter(|url| !pinned.contains(url) && !bootstrap.contains(url))
            .collect();
        for url in adopted.difference(&next) {
            self.endpoint.remove_relay(url).await;
        }
        for url in next.difference(&adopted) {
            self.endpoint
                .insert_relay(url.clone(), Arc::new(relay_config(url.clone(), None)))
                .await;
        }
        *adopted = next;
    }

    /// Joins the mesh `config` names, keeping its records in `db`.
    pub async fn start_mesh(&self, config: &mesh::MeshConfig, db: &std::path::Path) -> Result<()> {
        // Reserve initialization before opening a database or spawning self-owned tasks.
        let mut started = false;
        self.mesh
            .get_or_try_init(|| {
                started = true;
                mesh::Mesh::start(self, config, db)
            })
            .await?;
        ensure!(started, "the mesh already started");
        Ok(())
    }

    pub fn mesh(&self) -> Option<Arc<mesh::Mesh>> {
        self.mesh.get().cloned()
    }

    /// Advertises this Node on the LAN and finds the other member Nodes there; `wake` hears
    /// which one appeared. Without mDNS, dialing keeps the other addresses.
    pub fn start_lan(&self, wake: impl Fn(&str) + Send + Sync + 'static) {
        let sockets = self.endpoint.bound_sockets();
        let Some(port) = sockets.first().map(SocketAddr::port) else {
            return;
        };
        // An address family listening on another port, or not at all, would be advertised
        // with a port that does not answer.
        let listens = |v6: bool| {
            sockets
                .iter()
                .any(|s| s.is_ipv6() == v6 && s.port() == port)
        };
        let off = [
            (false, mdns_sd::IfKind::IPv4),
            (true, mdns_sd::IfKind::IPv6),
        ]
        .into_iter()
        .filter(|(v6, _)| !listens(*v6))
        .map(|(_, kind)| kind)
        .collect();
        match lan::Lan::start(device_id(&self.endpoint.id()), port, off, Box::new(wake)) {
            Ok(lan) => {
                let _ = self.lan.set(lan);
            }
            Err(error) => tracing::warn!(event = "lan.off", %error, "LAN discovery is off"),
        }
    }

    /// Withdraws this Node's LAN advert before it exits.
    pub async fn stop_lan(&self) {
        if let Some(lan) = self.lan.get() {
            lan.stop().await;
        }
    }

    /// `members` are the other member Nodes of `network`; `None` stops advertising.
    pub fn refresh_lan(&self, network: Option<&str>, members: &[String]) {
        if let Some(lan) = self.lan.get() {
            lan.refresh(network, members);
        }
    }

    /// Changes this Node noticed in its network; the latest one, `None` before any.
    pub fn network_changes(&self) -> tokio::sync::watch::Receiver<Option<NetworkChange>> {
        self.changes.subscribe()
    }

    pub fn last_network_change(&self) -> Option<NetworkChange> {
        *self.changes.borrow()
    }

    /// The endpoint's home relays and whether it is connected to each.
    pub fn home_relays(&self) -> Vec<HomeRelay> {
        use iroh::Watcher as _;
        self.endpoint
            .home_relay_status()
            .get()
            .into_iter()
            .map(|status| HomeRelay {
                url: status.url().to_string(),
                connected: status.is_connected(),
            })
            .collect()
    }

    /// Hears the endpoint's address and home relay changes and the computer waking from sleep,
    /// and handles each through [`Net::network_changed`].
    pub fn watch_network(self: &Arc<Self>) {
        let net = Arc::downgrade(self);
        let watcher = self.endpoint.watch_addr();
        tokio::spawn(watch_network(net, watcher));
    }

    /// Paths over the old network may be dead while QUIC still holds them open, so the SYNC
    /// and RPC connections this Node dialed close and the next request dials again. CLIENT and
    /// SERVICE carry a session and a transfer, which QUIC moves to the new path.
    pub async fn network_changed(&self, source: ChangeSource) {
        tracing::info!(event = "net.changed", ?source, "the network changed");
        self.endpoint.network_change().await;
        let mut closed = Vec::new();
        self.connections
            .lock()
            .expect("connection cache")
            .retain(|(_, alpn), connection| {
                if connection.close_reason().is_some() {
                    return false;
                }
                let keep = !redialed_on_change(alpn);
                if !keep {
                    closed.push(connection.clone());
                }
                keep
            });
        for connection in closed {
            connection.close(0u32.into(), b"network changed");
        }
        if let Some(mesh) = self.mesh.get() {
            mesh.network_changed();
        }
        self.changes.send_replace(Some(NetworkChange {
            at_ms: crate::clock::now_ms(),
            source,
        }));
    }

    pub async fn forget(&self, device_id: &str) {
        if let Ok(id) = endpoint_id(device_id) {
            self.lookup.forget(id);
            self.close_connections(id, b"revoked");
            self.links.lock().expect("link counts").remove(&id);
            let mut relays = self.relays.lock().await;
            let bootstrap = self.bootstrap.lock().await;
            let adopted = self.adopted.lock().await;
            if let Some((url, _)) = relays.members.remove(&id)
                && !relays.contains(&url)
                && !bootstrap.contains(&url)
                && !adopted.contains(&url)
            {
                self.endpoint.remove_relay(&url).await;
            }
        }
    }

    /// Uses current admission on the next SYNC dial while active requests finish.
    pub fn forget_sync_connection(&self, device_id: &str) {
        if let Ok(id) = endpoint_id(device_id) {
            self.connections
                .lock()
                .expect("connection cache")
                .remove(&(id, SYNC));
        }
    }

    /// Drops connections to a peer that restarted, except `current`, which its new process
    /// answered on. QUIC cannot tell they are dead until its idle timeout, so requests on them
    /// would hang that long.
    pub fn peer_restarted(&self, device_id: &str, current: Option<&Connection>) {
        if let Ok(id) = endpoint_id(device_id) {
            let current = current.map(Connection::stable_id);
            self.connections
                .lock()
                .expect("connection cache")
                .retain(|(peer, _), connection| {
                    let keep = *peer != id || Some(connection.stable_id()) == current;
                    if !keep {
                        connection.close(0u32.into(), b"peer restarted");
                    }
                    keep
                });
        }
    }

    pub fn drop_connection(&self, connection: &Connection, alpn: &'static [u8], reason: &[u8]) {
        let key = (connection.remote_id(), alpn);
        let mut connections = self.connections.lock().expect("connection cache");
        if connections
            .get(&key)
            .is_some_and(|cached| cached.stable_id() == connection.stable_id())
        {
            connections.remove(&key);
        }
        drop(connections);
        connection.close(0u32.into(), reason);
    }

    /// Removes any closed connection handles from the cache.
    pub fn prune_closed_connections(&self) {
        self.connections
            .lock()
            .expect("connection cache")
            .retain(|_, connection| connection.close_reason().is_none());
    }

    #[cfg(test)]
    pub(crate) fn cached_connection_count(&self) -> usize {
        self.connections.lock().expect("connection cache").len()
    }

    fn close_connections(&self, id: EndpointId, reason: &[u8]) {
        let mut connections = self.connections.lock().expect("connection cache");
        connections.retain(|(peer, _), connection| {
            let keep = *peer != id;
            if !keep {
                connection.close(0u32.into(), reason);
            }
            keep
        });
    }

    async fn dial(
        &self,
        id: EndpointId,
        device_id: &str,
        alpn: &'static [u8],
    ) -> Result<Connection> {
        tokio::time::timeout(DIAL_TIMEOUT, async {
            let mut addresses = self
                .lookup
                .get_endpoint_info(id)
                .map(|info| info.addrs().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            let lan = self.lan.get().map(|lan| lan.hints(device_id));
            addresses.extend(lan.into_iter().flatten().map(iroh::TransportAddr::Ip));
            self.endpoint
                .connect(EndpointAddr::from_parts(id, addresses), alpn)
                .await
        })
        .await
        .map_err(|_| Unanswered::error("peer did not answer in time".into()))?
        .map_err(|error| Unanswered::error(format!("peer is unreachable: {error}")))
    }

    /// Dials a fresh connection without caching it, for one-shot protocols that close on completion.
    pub async fn connect_once(&self, device_id: &str, alpn: &'static [u8]) -> Result<Connection> {
        let id = endpoint_id(device_id)?;
        ensure!(id != self.endpoint.id(), "a Node does not dial itself");
        self.prune_closed_connections();
        self.dial(id, device_id, alpn).await
    }

    /// Reuses an open connection; otherwise dials through the address book within `DIAL_TIMEOUT`.
    pub async fn connect(&self, device_id: &str, alpn: &'static [u8]) -> Result<Connection> {
        let id = endpoint_id(device_id)?;
        ensure!(id != self.endpoint.id(), "a Node does not dial itself");
        let key = (id, alpn);
        let _dial_guard = loop {
            {
                let mut connections = self.connections.lock().expect("connection cache");
                connections.retain(|_, connection| connection.close_reason().is_none());
                if let Some(connection) = connections.get(&key) {
                    return Ok(connection.clone());
                }
            }
            let waiter = {
                let mut dialing = self.dialing.lock().expect("connection dialing");
                if let Some(existing) = dialing.get(&key) {
                    Some(existing.clone().notified_owned())
                } else {
                    let notify = Arc::new(tokio::sync::Notify::new());
                    dialing.insert(key, notify.clone());
                    break DialGuard {
                        dialing: self.dialing.clone(),
                        key,
                        notify,
                    };
                }
            };
            if let Some(notified) = waiter {
                notified.await;
            }
        };
        let connection = self.dial(id, device_id, alpn).await?;
        let stable_id = connection.stable_id();
        {
            let mut connections = self.connections.lock().expect("connection cache");
            connections.retain(|_, cached| cached.close_reason().is_none());
            if let Some(existing) = connections.get(&key) {
                connection.close(0u32.into(), b"duplicate");
                return Ok(existing.clone());
            }
            connections.insert(key, connection.clone());
        }
        self.reap_on_close(key, stable_id, &connection);
        if alpn == SYNC {
            self.links
                .lock()
                .expect("link counts")
                .entry(id)
                .and_modify(|counts| counts.redials += 1)
                .or_default();
            self.count_link(id, &connection);
        }
        Ok(connection)
    }

    /// Evicts a cached connection entry as soon as the QUIC connection closes, without holding a
    /// strong reference to either the connection or the cache map.
    fn reap_on_close(
        &self,
        key: (EndpointId, &'static [u8]),
        stable_id: usize,
        connection: &Connection,
    ) {
        let weak_map = Arc::downgrade(&self.connections);
        let closed = connection.weak_handle().closed();
        tokio::spawn(async move {
            let _ = closed.await;
            if let Some(connections) = weak_map.upgrade() {
                let mut connections = connections.lock().expect("connection cache");
                if connections
                    .get(&key)
                    .is_some_and(|cached| cached.stable_id() == stable_id)
                {
                    connections.remove(&key);
                }
            }
        });
    }

    /// Counts the times this dialed SYNC connection switches to another path, direct addresses
    /// and relays alike, and its close unless this Node closed or dropped it. Only SYNC counts, so one outage counts once
    /// per peer. The task holds no strong reference: the connection still closes when the last
    /// user drops it.
    fn count_link(&self, id: EndpointId, connection: &Connection) {
        let links = self.links.clone();
        let bump = move |change: fn(&mut LinkCounts)| {
            if let Some(counts) = links.lock().expect("link counts").get_mut(&id) {
                change(counts);
            }
        };
        let weak = connection.weak_handle();
        // Subscribed while a strong reference exists, so neither misses the close.
        let mut events = connection.path_events();
        let closed = weak.closed();
        let mut last = selected_addr(connection);
        tokio::spawn(async move {
            while let Some(event) = events.next().await {
                let selected = match event {
                    iroh::endpoint::PathEvent::Selected { remote_addr, .. } => Some(remote_addr),
                    iroh::endpoint::PathEvent::Lagged { .. } => weak
                        .upgrade()
                        .and_then(|connection| selected_addr(&connection)),
                    _ => None,
                };
                if selected.is_some() {
                    if last.is_some() && selected != last {
                        bump(|counts| counts.path_changes += 1);
                    }
                    last = selected;
                }
            }
            if closed.await.is_some_and(|closed| {
                !matches!(
                    closed.reason,
                    iroh::endpoint::ConnectionError::LocallyClosed
                )
            }) {
                bump(|counts| counts.disconnects += 1);
            }
        });
    }

    pub fn path_kind(&self, device_id: &str) -> Option<PathKind> {
        self.link(device_id).0
    }

    /// The selected path to a peer over the dialed SYNC connection, else any dialed one, and its
    /// round-trip time on that same connection.
    pub fn link(&self, device_id: &str) -> (Option<PathKind>, Option<u32>) {
        let Ok(id) = endpoint_id(device_id) else {
            return (None, None);
        };
        let connections = self.connections.lock().expect("connection cache");
        let sync = connections.get(&(id, SYNC)).into_iter();
        let others = connections
            .iter()
            .filter(|((peer, alpn), _)| *peer == id && *alpn != SYNC)
            .map(|(_, connection)| connection);
        sync.chain(others)
            .find_map(selected_link)
            .map_or((None, None), |(path, rtt)| {
                let kind = match path {
                    SelectedPath::Direct => PathKind::Direct,
                    SelectedPath::Relay { .. } => PathKind::Relay,
                };
                (Some(kind), Some(rtt))
            })
    }

    pub fn link_counts(&self, device_id: &str) -> LinkCounts {
        endpoint_id(device_id)
            .ok()
            .and_then(|id| self.links.lock().expect("link counts").get(&id).copied())
            .unwrap_or_default()
    }

    /// One request on its own stream; the response is the stream's only frame.
    pub async fn request(
        &self,
        device_id: &str,
        alpn: &'static [u8],
        request: &Value,
        timeout: Duration,
    ) -> Result<Value> {
        self.request_with_send_boundary(device_id, alpn, request, timeout, std::convert::identity)
            .await
    }

    pub(crate) async fn request_with_send_boundary(
        &self,
        device_id: &str,
        alpn: &'static [u8],
        request: &Value,
        timeout: Duration,
        after_send: fn(anyhow::Error) -> anyhow::Error,
    ) -> Result<Value> {
        let (answer, _) = self
            .request_with_connection(device_id, alpn, request, timeout, after_send)
            .await?;
        Ok(answer)
    }

    /// Returns the connection used by this request together with the response.
    pub(crate) async fn request_with_connection(
        &self,
        device_id: &str,
        alpn: &'static [u8],
        request: &Value,
        timeout: Duration,
        after_send: fn(anyhow::Error) -> anyhow::Error,
    ) -> Result<(Value, Connection)> {
        let connection = self.connect(device_id, alpn).await?;
        let mut sending = false;
        let mut answered = false;
        let result = tokio::time::timeout(
            timeout,
            call_with_send_boundary(&connection, request, &mut sending, &mut answered),
        )
        .await
        .map_err(|_| Unanswered::error("peer response timed out; outcome may be unknown".into()))
        .flatten();
        if result.is_err() && !answered && connection.close_reason().is_none() {
            // The peer may have restarted, or the path died, behind a connection QUIC still
            // thinks is open. Only this one closes: a client session forwarded to the same peer
            // may still be moving to a new path.
            self.drop_connection(&connection, alpn, b"peer did not answer");
        }
        let answer = if sending {
            result.map_err(|error| after_peer_send(error, after_send))?
        } else {
            result?
        };
        Ok((answer, connection))
    }

    pub async fn close(&self) {
        if let Some(mesh) = self.mesh.get() {
            mesh.close().await;
        }
        self.endpoint.close().await;
    }
}

fn relay_config(url: RelayUrl, token: Option<String>) -> iroh::RelayConfig {
    let config = iroh::RelayConfig::new(url, None);
    match token {
        Some(token) => config.with_auth_token(token),
        None => config,
    }
}

pub async fn call(connection: &Connection, request: &Value) -> Result<Value> {
    call_with_send_boundary(connection, request, &mut false, &mut false).await
}

/// `answered` turns true once the peer ended the response stream, whatever it said.
async fn call_with_send_boundary(
    connection: &Connection,
    request: &Value,
    sending: &mut bool,
    answered: &mut bool,
) -> Result<Value> {
    let (mut send, mut recv) = connection
        .open_bi()
        .await
        .map_err(|error| anyhow!("peer connection closed: {error}"))?;
    let frame = encode_frame(request)?;
    *sending = true;
    send_frame(&mut send, &frame).await?;
    send.finish().ok();
    let response = read_frame(&mut recv).await?;
    *answered = true;
    let response = response.context("peer closed the stream without answering")?;
    check_peer_reply(&response)?;
    Ok(response)
}

pub async fn write_frame(send: &mut SendStream, value: &Value) -> Result<()> {
    send_frame(send, &encode_frame(value)?).await
}

fn encode_frame(value: &Value) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() <= MAX_FRAME, "frame too large");
    let mut frame = (bytes.len() as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(&bytes);
    Ok(frame)
}

async fn send_frame(send: &mut SendStream, frame: &[u8]) -> Result<()> {
    send.write_all(frame)
        .await
        .map_err(|error| anyhow!("peer stream failed: {error}"))
}

/// `None` when the peer finished the stream cleanly between frames.
pub async fn read_frame(recv: &mut RecvStream) -> Result<Option<Value>> {
    read_frame_within(recv, MAX_FRAME).await
}

/// A frame of at most `max` bytes, read straight into `T`.
async fn read_frame_within<T: serde::de::DeserializeOwned>(
    recv: &mut RecvStream,
    max: usize,
) -> Result<Option<T>> {
    let mut length = [0u8; 4];
    match recv.read_exact(&mut length).await {
        Ok(()) => {}
        Err(ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(error) => bail!("peer stream failed: {error}"),
    }
    let length = u32::from_be_bytes(length) as usize;
    ensure!(length <= max, "frame too large");
    let mut bytes = vec![0; length];
    recv.read_exact(&mut bytes)
        .await
        .map_err(|error| anyhow!("peer stream failed: {error}"))?;
    Ok(Some(
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid request"))?,
    ))
}

/// Answers each stream of `connection` with `handle`, one stream at a time per task.
pub async fn serve_streams<F, Fut>(connection: Connection, handle: F)
where
    F: Fn(Value) -> Fut + Clone + Send + 'static,
    Fut: std::future::Future<Output = Result<Value>> + Send,
{
    serve_streams_within(connection, None, MAX_FRAME, handle).await
}

type PeerEntries = Arc<Mutex<BTreeMap<EndpointId, Weak<PeerQuota>>>>;

#[derive(Default)]
pub(crate) struct PeerQuotas<const PER_PEER: usize>(PeerEntries);

/// Keep this guard for the whole connection, including all outstanding stream replies.
pub(crate) struct PeerQuota {
    remote: EndpointId,
    entries: PeerEntries,
    pub(crate) slots: Arc<tokio::sync::Semaphore>,
}

impl<const PER_PEER: usize> PeerQuotas<PER_PEER> {
    pub(crate) fn for_peer(&self, remote: EndpointId) -> Arc<PeerQuota> {
        let mut entries = self.0.lock().expect("peer quotas");
        if let Some(peer) = entries.get(&remote).and_then(Weak::upgrade) {
            return peer;
        }
        let peer = Arc::new(PeerQuota {
            remote,
            entries: self.0.clone(),
            slots: Arc::new(tokio::sync::Semaphore::new(PER_PEER)),
        });
        entries.insert(remote, Arc::downgrade(&peer));
        peer
    }
}

impl Drop for PeerQuota {
    fn drop(&mut self) {
        let mut entries = self.entries.lock().expect("peer quotas");
        // A reconnect may have replaced this entry before the last guard took the lock.
        if entries
            .get(&self.remote)
            .is_some_and(|entry| std::ptr::eq(entry.as_ptr(), self))
        {
            entries.remove(&self.remote);
        }
    }
}

/// Bounds a protocol anyone may call: at most the first semaphore's permits of streams are
/// answered at once across every connection sharing it, the second's from the one remote, each
/// within the duration; a stream past any is closed unanswered.
pub type StreamLimit = (
    Arc<tokio::sync::Semaphore>,
    Arc<tokio::sync::Semaphore>,
    Duration,
);

/// [`serve_streams`] under `limit`, for requests of at most `max_request` bytes, each read
/// straight into `T`.
pub async fn serve_streams_within<T, F, Fut>(
    connection: Connection,
    limit: Option<StreamLimit>,
    max_request: usize,
    handle: F,
) where
    T: serde::de::DeserializeOwned + Send + 'static,
    F: Fn(T) -> Fut + Clone + Send + 'static,
    Fut: std::future::Future<Output = Result<Value>> + Send,
{
    serve_streams_within_read_timeout(connection, limit, None, max_request, handle).await
}

/// Like [`serve_streams_within`], but bounds reading the request frame separately so an
/// unauthenticated slow sender cannot hold a slot for the full handler timeout.
pub(crate) async fn serve_streams_within_read_timeout<T, F, Fut>(
    connection: Connection,
    limit: Option<StreamLimit>,
    read_timeout: Option<Duration>,
    max_request: usize,
    handle: F,
) where
    T: serde::de::DeserializeOwned + Send + 'static,
    F: Fn(T) -> Fut + Clone + Send + 'static,
    Fut: std::future::Future<Output = Result<Value>> + Send,
{
    let mut replies = FuturesUnordered::new();
    loop {
        tokio::select! {
            stream = connection.accept_bi() => {
                let Ok((mut send, mut recv)) = stream else { break };
                let (permit, within) = match &limit {
                    Some((open, remote, within)) => match (
                        remote.try_acquire(),
                        open.try_acquire(),
                    ) {
                        (Ok(remote), Ok(open)) => (Some((remote, open)), Some(*within)),
                        _ => continue,
                    },
                    None => (None, None),
                };
                let handle = handle.clone();
                replies.push(std::panic::AssertUnwindSafe(async move {
                    let _permit = permit;
                    let reply = async move {
                    let read = match read_timeout {
                        Some(timeout) => match tokio::time::timeout(timeout, read_frame_within::<T>(&mut recv, max_request)).await {
                            Ok(result) => result,
                            Err(_) => return,
                        },
                        None => read_frame_within::<T>(&mut recv, max_request).await,
                    };
                    let response = match read {
                        Ok(Some(request)) => handle(request)
                            .await
                            .unwrap_or_else(peer_failure),
                        Ok(None) => return,
                        Err(error) => peer_failure(error),
                    };
                    if write_frame(&mut send, &response).await.is_ok() {
                        send.finish().ok();
                        let _ = send.stopped().await;
                    }
                    };
                    match within {
                        Some(within) => {
                            let _ = tokio::time::timeout(within, reply).await;
                        }
                        None => reply.await,
                    }
                }).catch_unwind());
            }
            Some(result) = replies.next(), if !replies.is_empty() => {
                if result.is_err() {
                    tracing::warn!(event = "net.request_panicked", "peer request handler panicked");
                }
            }
        }
    }
}

/// A relay this Node runs on loopback, behind a front on `listen` that limits connections per
/// address and meters each endpoint's bytes.
pub struct RelayServer {
    server: iroh_relay::server::Server,
    /// Where devices reach the relay.
    pub addr: SocketAddr,
    front: Front,
}

struct Front(Option<tokio::task::JoinHandle<()>>);
impl Front {
    async fn shutdown(&mut self) {
        if let Some(task) = self.0.as_mut() {
            // Keep ownership during the await so cancellation still reaches the Drop fallback.
            task.abort();
            if let Err(error) = task.await
                && !error.is_cancelled()
            {
                tracing::error!(event = "relay.front_shutdown_failed", %error);
            }
            drop(self.0.take());
        }
    }
}
impl Drop for Front {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

impl RelayServer {
    pub async fn shutdown(mut self) {
        self.front.shutdown().await;
        let _ = self.server.shutdown().await;
    }
}

/// The relay this Node runs; `access` decides who it admits, `rate` caps the bytes a second it
/// reads from each connection and `per_ip` the connections one client address holds. `usage`
/// learns from `access` which endpoint each front connection carries.
pub async fn spawn_relay(
    listen: SocketAddr,
    access: Arc<dyn iroh_relay::server::DynAccessControl>,
    rate: Option<NonZeroU32>,
    per_ip: Option<NonZeroUsize>,
    usage: Arc<relay::Usage>,
) -> Result<RelayServer> {
    let refused =
        |error: &dyn std::fmt::Display| anyhow!("relay failed to start on {listen}: {error}");
    // The relay never sees client addresses, so a front counts them and passes the bytes on to
    // the relay on loopback.
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .map_err(|error| refused(&error))?;
    let mut relay =
        iroh_relay::server::RelayConfig::new(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
    relay.access = access;
    relay.limits.client_rx = rate.map(|rate| {
        let mut limit = iroh_relay::server::ClientRateLimit::new(rate);
        // Keep the burst explicit for the official relay. The iroh default is rate / 10,
        // which gives a 4 MiB/s connection a bounded burst of about 400 KiB.
        limit.max_burst_bytes = NonZeroU32::new((rate.get() / 10).max(1));
        limit
    });
    let mut config = iroh_relay::server::ServerConfig::default();
    config.relay = Some(relay);
    let server = iroh_relay::server::Server::spawn(config)
        .await
        .map_err(|error| refused(&error))?;
    let relay = server.http_addr().context("relay listener missing")?;
    Ok(RelayServer {
        server,
        addr: listener.local_addr()?,
        front: Front(Some(tokio::spawn(relay_front(
            listener, relay, per_ip, usage,
        )))),
    })
}

/// Passes each connection on to the relay unless its client address already holds `per_ip`,
/// giving it a private binding in a header the relay's access check reads, and counts its bytes.
async fn relay_front(
    listener: tokio::net::TcpListener,
    relay: SocketAddr,
    per_ip: Option<NonZeroUsize>,
    usage: Arc<relay::Usage>,
) {
    let shares = Shares::default();
    let mut connections = tokio::task::JoinSet::new();
    let mut flush = tokio::time::interval(Duration::from_secs(60));
    loop {
        tokio::select! {
            Some(_) = connections.join_next() => {}
            _ = flush.tick() => usage.flush(),
            accepted = listener.accept() => match accepted {
                Ok((client, peer)) => {
                    // A refused connection closes as it drops.
                    let share = match per_ip {
                        Some(limit) => match shares.take(peer.ip(), limit) {
                            Some(share) => Some(share),
                            None => continue,
                        },
                        None => None,
                    };
                    connections.spawn(front_connection(client, relay, share, usage.clone()));
                }
                // Out of descriptors, say; retrying at once would spin.
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            },
        }
    }
}

async fn front_connection(
    mut client: tokio::net::TcpStream,
    relay: SocketAddr,
    _share: Option<Share>,
    usage: Arc<relay::Usage>,
) {
    use std::sync::atomic::Ordering;
    use tokio::io::AsyncWriteExt as _;
    let (front, counter, _guard) = usage.open_front();
    // The relay sends small QUIC datagrams that must not wait to coalesce.
    let _ = client.set_nodelay(true);
    // A client gone without closing would otherwise keep its share.
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(60))
        .with_interval(Duration::from_secs(15));
    let _ = socket2::SockRef::from(&client).set_tcp_keepalive(&keepalive);
    let head = tokio::time::timeout(
        Duration::from_secs(10),
        relay::read_head(&mut client, &front),
    );
    let Ok(Some((head, received))) = head.await else {
        return;
    };
    counter.read.fetch_add(received as u64, Ordering::Relaxed);
    let Ok(mut relay) = tokio::net::TcpStream::connect(relay).await else {
        return;
    };
    let _ = relay.set_nodelay(true);
    if relay.write_all(&head).await.is_err() {
        return;
    }
    let (from_client, to_client) = client.split();
    let (from_relay, to_relay) = relay.split();
    // Either side ending closes both, so a half-closed peer keeps no share.
    tokio::select! {
        _ = relay::pump(from_client, to_relay, &counter.read, &counter.budget) => {}
        _ = relay::pump(from_relay, to_client, &counter.written, &counter.budget) => {}
        _ = counter.stop.notified() => {}
    }
}

/// What each client address holds of a per-address limit.
#[derive(Clone, Default)]
pub struct Shares(Arc<Mutex<HashMap<IpAddr, usize>>>);

impl Shares {
    /// One more for `ip`'s client address, unless it already holds `limit`.
    pub fn take(&self, ip: IpAddr, limit: NonZeroUsize) -> Option<Share> {
        let client = client_address(ip);
        let mut held = self.0.lock().expect("address shares");
        let count = held.entry(client).or_default();
        (*count < limit.get()).then(|| {
            *count += 1;
            Share(self.clone(), client)
        })
    }
}

/// One share of a client address, given back when dropped.
pub struct Share(Shares, IpAddr);
impl Drop for Share {
    fn drop(&mut self) {
        let mut held = (self.0).0.lock().expect("address shares");
        if let Some(count) = held.get_mut(&self.1) {
            *count -= 1;
            if *count == 0 {
                held.remove(&self.1);
            }
        }
    }
}

/// The address one client controls: an IPv4 address, or the /56 of an IPv6 one, which ISPs
/// commonly delegate to a single subscriber.
pub fn client_address(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & (u128::MAX << 72))),
        v4 => v4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_and_gateway_replies_preserve_refusals_and_unknown_writes() {
        use vibeface_protocol::OutcomeUnknown;

        fn transport_failure(error: anyhow::Error) -> anyhow::Error {
            error.context(OutcomeUnknown("no answer".into()))
        }
        let rejected = peer_failure(anyhow!("outside allowed roots"));
        let refused = after_peer_send(check_peer_reply(&rejected).unwrap_err(), transport_failure);
        assert!(refused.is::<PeerRefusal>());
        assert!(!refused.is::<OutcomeUnknown>());
        let missing = after_peer_send(anyhow!("connection closed"), transport_failure);
        assert!(missing.is::<OutcomeUnknown>());
        let relayed = peer_failure(missing);
        assert_eq!(relayed["code"], OutcomeUnknown::CODE);
        let forwarded = after_peer_send(check_peer_reply(&relayed).unwrap_err(), transport_failure);
        assert!(forwarded.is::<OutcomeUnknown>());
        assert_eq!(forwarded.to_string(), "no answer");
    }

    #[test]
    fn reconnects_share_only_the_current_peer_quota() {
        let peers = PeerQuotas::<1>::default();
        let remote = SecretKey::from_bytes(&[1; 32]).public();
        let other = SecretKey::from_bytes(&[2; 32]).public();
        let first = peers.for_peer(remote);
        let permit = first.slots.try_acquire().unwrap();
        assert!(peers.for_peer(remote).slots.try_acquire().is_err());
        assert!(peers.for_peer(other).slots.try_acquire().is_ok());
        assert!(
            PeerQuotas::<1>::default()
                .for_peer(remote)
                .slots
                .try_acquire()
                .is_ok()
        );
        drop(permit);

        // Simulate a reconnect replacing a dead weak entry before its destructor runs.
        peers.0.lock().unwrap().remove(&remote);
        let next = peers.for_peer(remote);
        drop(first);
        assert!(Arc::ptr_eq(&next, &peers.for_peer(remote)));
        drop(next);
        assert!(peers.0.lock().unwrap().is_empty());
    }

    #[test]
    fn relay_settings_are_validated() {
        let relay = |url: &str, token: Option<&str>| Relay {
            url: url.into(),
            token: token.map(Into::into),
        };
        let token = "ab".repeat(32);
        let mut config = NetworkConfig {
            relays: vec![
                relay("https://relay.example", None),
                relay("https://private.example", Some(&token)),
            ],
            ..Default::default()
        };
        config.validate().unwrap();
        config.relays = vec![relay("https://user:secret@relay.example", None)];
        assert!(config.validate().is_err());
        config.relays = vec![relay("https://relay.example", Some("short"))];
        assert!(config.validate().is_err(), "tokens are 64 hex characters");
        config.relays = vec![
            relay("https://relay.example", None),
            relay("https://relay.example/", Some(&token)),
        ];
        assert!(config.validate().is_err(), "a relay is listed once");
        config.relays.clear();
        config.relay_url = Some("https://relay.example".into());
        assert!(config.validate().is_err(), "relay_url alone runs nothing");
        config.relay_listen = Some("0.0.0.0:3340".parse().unwrap());
        config.validate().unwrap();
        config.relay_url = None;
        assert!(config.validate().is_err());
        config.relay_listen = Some("127.0.0.1:3340".parse().unwrap());
        assert_eq!(
            config.own_relay().unwrap().unwrap().to_string(),
            "http://127.0.0.1:3340/"
        );
        config.relay_operator_token = Some(token.clone());
        config.relay_rate = NonZeroU32::new(65536);
        config.relay_max_clients = NonZeroUsize::new(512);
        config.relay_max_clients_per_ip = NonZeroUsize::new(16);
        config.relay_blocked = vec![
            crate::crypto::LocalIdentity::generate()
                .device_id()
                .unwrap(),
        ];
        config.validate().unwrap();
        config.relay_open = true;
        assert!(config.validate().is_err(), "an open relay asks no token");
        config.relay_operator_token = None;
        config.validate().unwrap();
        config.relay_max_clients = None;
        assert!(config.validate().is_err(), "an open relay is bounded");
        config.relay_max_clients = NonZeroUsize::new(512);
        config.relay_rate = None;
        assert!(config.validate().is_err(), "an open relay is paced");
        config.relay_rate = NonZeroU32::new(65536);
        config.relay_blocked = vec!["not-a-device".into()];
        assert!(config.validate().is_err());
        config.relay_blocked.clear();
        config.relay_listen = None;
        assert!(
            config.validate().is_err(),
            "admission and limits belong to a running relay"
        );
    }

    #[test]
    fn a_client_address_is_an_ipv4_address_or_an_ipv6_slash_56() {
        let address = |ip: &str| client_address(ip.parse().unwrap()).to_string();
        assert_eq!(address("203.0.113.7"), "203.0.113.7");
        assert_eq!(address("::ffff:203.0.113.7"), "203.0.113.7");
        assert_eq!(address("2001:db8:1:2ff:3:4:5:6"), "2001:db8:1:200::");
        let shares = Shares::default();
        let two = NonZeroUsize::new(2).unwrap();
        let first = shares.take("2001:db8::1".parse().unwrap(), two).unwrap();
        let _second = shares
            .take("2001:db8:0:1::2".parse().unwrap(), two)
            .unwrap();
        assert!(
            shares
                .take("2001:db8:0:ff::3".parse().unwrap(), two)
                .is_none(),
            "one /56 holds two"
        );
        assert!(
            shares
                .take("2001:db8:0:100::3".parse().unwrap(), two)
                .is_some(),
            "the next /56 has its own"
        );
        drop(first);
        assert!(
            shares.take("2001:db8::3".parse().unwrap(), two).is_some(),
            "a dropped share is given back"
        );
    }

    /// A relay limited per address refuses the connection past the limit and admits it again
    /// once one closes from either end, with relay traffic passing through the front.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_front_holds_each_address_to_its_share() -> Result<()> {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let relay = spawn_relay(
            "127.0.0.1:0".parse()?,
            Arc::new(iroh_relay::server::AllowAll),
            None,
            NonZeroUsize::new(1),
            Default::default(),
        )
        .await?;
        let addr = relay.addr;
        let probe = move |headers: &'static str| async move {
            let mut stream = tokio::net::TcpStream::connect(addr).await?;
            let request = format!("GET /generate_204 HTTP/1.1\r\nHost: relay\r\n{headers}\r\n");
            stream.write_all(request.as_bytes()).await?;
            let mut head = [0; 12];
            let read =
                tokio::time::timeout(Duration::from_secs(5), stream.read(&mut head)).await??;
            Ok::<_, anyhow::Error>((stream, head[..read].to_vec()))
        };
        // The first connection the relay answers once the address's share is back, left open.
        let admitted = move |headers: &'static str| async move {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    match probe(headers).await {
                        Ok((stream, head)) if head == b"HTTP/1.1 204" => return stream,
                        _ => tokio::time::sleep(Duration::from_millis(50)).await,
                    }
                }
            })
            .await
        };
        let (held, head) = probe("").await?;
        assert_eq!(head, b"HTTP/1.1 204", "the relay answers through the front");
        // The front closes it unread, which the peer may see as a reset.
        let refused = probe("").await.map(|(_, head)| head);
        assert!(
            refused.as_ref().map_or(true, Vec::is_empty),
            "a second connection from the address is closed: {refused:?}"
        );
        drop(held);
        let _ended = admitted("Connection: close\r\n")
            .await
            .context("the closed connection's share never came back")?;
        // The relay closes `_ended` after answering, so the front ends it while the client
        // still holds its end open.
        admitted("")
            .await
            .context("a connection the relay closed kept its share")?;
        relay.shutdown().await;
        Ok(())
    }

    #[test]
    fn advertised_addresses_come_first_once() {
        let addr = |text: &str| text.parse::<SocketAddr>().unwrap();
        assert_eq!(
            advertised_first(
                &[addr("203.0.113.7:4792")],
                vec![addr("172.17.0.2:4792"), addr("203.0.113.7:4792")]
            ),
            [addr("203.0.113.7:4792"), addr("172.17.0.2:4792")]
        );
    }

    #[test]
    fn relay_tokens_depend_on_the_invite() {
        assert_ne!(relay_token(&"a".repeat(64)), relay_token(&"b".repeat(64)));
        assert_eq!(relay_token(&"a".repeat(64)).len(), 64);
    }

    #[test]
    fn the_public_node_settings_are_valid() -> Result<()> {
        // The default bootstrap node with an open relay.
        let public = NetworkConfig {
            mesh: mesh::MeshConfig::public()?,
            relay_listen: Some("0.0.0.0:3340".parse()?),
            relay_url: Some("http://203.0.113.7:3340".into()),
            relay_open: true,
            relay_rate: NonZeroU32::new(65536),
            relay_max_clients: NonZeroUsize::new(512),
            relay_max_clients_per_ip: NonZeroUsize::new(16),
            ..Default::default()
        };
        public.validate()?;
        Ok(())
    }

    #[test]
    fn duplicate_relay_urls_keep_the_credential() -> Result<()> {
        let url: RelayUrl = "https://relay.example".parse().unwrap();
        let other: RelayUrl = "https://other.example".parse().unwrap();
        let merged = merge_relays(vec![
            (url.clone(), Some("grant".into())),
            (url.clone(), None),
            (other.clone(), None),
            (other.clone(), Some("token".into())),
            (url.clone(), Some("later".into())),
        ]);
        assert_eq!(
            merged,
            vec![(url, Some("grant".into())), (other, Some("token".into()))]
        );
        Ok(())
    }

    #[test]
    fn signed_addresses_require_canonical_ids_and_gateway_origins() -> Result<()> {
        let identity = crate::crypto::LocalIdentity::generate();
        let device = identity.device_id()?;
        let network = identity.fixture_network_id()?;
        let record = AddressRecord {
            version: 1,
            network_id: network.clone(),
            device_id: device.clone(),
            seq: 1,
            endpoint: EndpointAddr::new(endpoint_id(&device)?),
            gateway_url: Some("https://node.example:8443".into()),
            relay: None,
        };
        let sign = |record: &AddressRecord| -> Result<SignedAddress> {
            let payload = serde_json::to_string(record)?;
            Ok(SignedAddress {
                signature: identity.sign_payload(ADDRESS_DOMAIN, payload.as_bytes())?,
                payload,
            })
        };
        let signed = sign(&record)?;
        assert_eq!(signed.open(&network)?, record);
        assert_eq!(signed.payload, serde_json::to_string(&record)?);
        for url in [
            "https://user:secret@node.example",
            "https://node.example?query=1",
            "https://node.example#fragment",
            "https://node.example/path",
        ] {
            let mut bad = record.clone();
            bad.gateway_url = Some(url.into());
            assert!(sign(&bad)?.open(&network).is_err(), "{url}");
        }
        assert!(endpoint_id(&device.to_uppercase()).is_err());
        assert!(endpoint_id(&"00".repeat(32)).is_err());
        Ok(())
    }

    #[test]
    fn only_interface_networks_count_and_a_rotating_ipv6_address_is_no_change() {
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        let before = local_networks([
            ip("192.168.1.8"),
            ip("2001:db8:1:2::8"),
            ip("2001:db8:1:2:aaaa::1"),
            ip("127.0.0.1"),
            ip("::1"),
            ip("fe80::1"),
            ip("169.254.0.9"),
        ]);
        assert_eq!(before, [ip("192.168.1.8"), ip("2001:db8:1:2::")].into());
        let rotated = local_networks([ip("192.168.1.8"), ip("2001:db8:1:2:bbbb::2")]);
        assert_eq!(
            before, rotated,
            "a new temporary address on the same prefix"
        );
        assert_ne!(
            before,
            local_networks([ip("10.0.0.4"), ip("2001:db8:1:2::8")])
        );
    }

    #[test]
    fn only_sync_and_rpc_redial_after_a_network_change() {
        assert!(redialed_on_change(SYNC) && redialed_on_change(RPC));
        assert!(!redialed_on_change(CLIENT) && !redialed_on_change(SERVICE));
    }

    #[test]
    fn a_change_right_after_a_wake_waits_for_the_gap_and_is_not_dropped() {
        let wake = tokio::time::Instant::now();
        let joined = wake + Duration::from_secs(3);
        assert_eq!(
            change_due(Some(wake), joined),
            wake + CHANGE_GAP,
            "a Wi-Fi joined 3 s after waking offline is handled once the gap ends"
        );
        let later = wake + CHANGE_GAP * 2;
        assert_eq!(change_due(Some(wake), later), later + CHANGE_SETTLE);
        assert_eq!(change_due(None, wake), wake + CHANGE_SETTLE);
    }

    #[test]
    fn a_gateway_counts_by_address_and_by_mac_only_once_both_sides_know_it() {
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        let gateway = |mac: [u8; 6], at: &str| netdev::NetworkDevice {
            mac_addr: netdev::MacAddr::from_octets(mac),
            ipv4: vec![at.parse().unwrap()],
            ipv6: Vec::new(),
        };
        let route = |name: &str, mac, at| {
            Route::of(name.into(), Some(&gateway(mac, at)), [ip("192.168.1.8")])
        };
        let home = route("en0", [1; 6], "192.168.1.1");
        assert!(
            !home.same(&route("en0", [2; 6], "192.168.1.1")),
            "another router handing out the same address is another network"
        );
        assert!(!home.same(&route("en5", [1; 6], "192.168.1.1")));
        assert!(!home.same(&route("en0", [1; 6], "192.168.1.254")));
        let unresolved = route("en0", [0; 6], "192.168.1.1");
        assert!(
            unresolved.same(&home) && home.same(&unresolved),
            "the gateway's MAC resolving later is no change"
        );
        assert!(!unresolved.same(&route("en0", [0; 6], "192.168.1.254")));

        // Another router behind the same address: its MAC is unknown in the first round and
        // resolves in the next.
        let mut swapped = route("en0", [0; 6], "192.168.1.1");
        swapped.remember(&home);
        assert!(swapped.same(&home));
        let mut resolved = route("en0", [2; 6], "192.168.1.1");
        resolved.remember(&swapped);
        assert!(
            !resolved.same(&swapped),
            "the new router shows once resolved"
        );
        let mut elsewhere = route("en0", [0; 6], "192.168.1.254");
        elsewhere.remember(&home);
        assert_eq!(elsewhere.mac, None, "only the same gateway keeps a MAC");
    }

    #[test]
    fn gateways_compare_as_a_set_without_ipv6_link_local_routers() {
        let gateway = |v4: &[&str], v6: &[&str]| netdev::NetworkDevice {
            mac_addr: netdev::MacAddr::zero(),
            ipv4: v4.iter().map(|ip| ip.parse().unwrap()).collect(),
            ipv6: v6.iter().map(|ip| ip.parse().unwrap()).collect(),
        };
        let route = |device| Route::of("en0".into(), Some(&device), []);
        let home = route(gateway(&["192.168.1.1", "192.168.1.2"], &["fe80::1"]));
        assert!(home.same(&route(gateway(
            &["192.168.1.2", "192.168.1.1"],
            &["fe80::2", "fe80::1"]
        ))));
        assert!(!home.same(&route(gateway(&["192.168.1.1"], &["2001:db8::1"]))));
        let ipv6_only = Networks::of(Route::default(), [route(gateway(&[], &["fe80::1"]))]);
        assert_eq!(
            ipv6_only.physical.len(),
            1,
            "a link-local router still routes"
        );
    }

    #[test]
    fn interfaces_virtual_by_kind_are_not_physical() {
        use netdev::interface::types::InterfaceType;
        let interface = |kind, description: &str| {
            let mut interface = netdev::Interface::dummy();
            interface.name = "{4d36e972-e325-11ce-bfc1-08002be10318}".into();
            interface.if_type = kind;
            interface.description = Some(description.into());
            interface
        };
        let ethernet = InterfaceType::Ethernet;
        assert!(!virtual_kind(&interface(ethernet, "Intel(R) Ethernet")));
        assert!(virtual_kind(&interface(ethernet, "TAP-Windows Adapter V9")));
        assert!(virtual_kind(&interface(InterfaceType::Tunnel, "")));
        assert!(virtual_kind(&interface(
            InterfaceType::ProprietaryVirtual,
            ""
        )));
    }

    #[test]
    fn physical_interfaces_count_under_a_vpn_and_bridges_do_not() {
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        let gateway = |at: &str| netdev::NetworkDevice {
            mac_addr: netdev::MacAddr::zero(),
            ipv4: vec![at.parse().unwrap()],
            ipv6: Vec::new(),
        };
        let route = |name: &str, at: Option<&str>, addr: &str| {
            Route::of(name.into(), at.map(gateway).as_ref(), [ip(addr)])
        };
        let vpn = || route("utun4", None, "10.8.0.2");
        let home = Networks::of(vpn(), [route("en0", Some("192.168.1.1"), "192.168.1.8")]);
        let cafe = Networks::of(vpn(), [route("en0", Some("172.16.0.1"), "172.16.0.9")]);
        assert!(
            !home.same(&cafe),
            "Wi-Fi changes under a full-tunnel VPN whose default route stays"
        );
        let with_bridges = Networks::of(
            vpn(),
            [
                route("en0", Some("192.168.1.1"), "192.168.1.8"),
                route("docker0", None, "172.17.0.1"),
                route("br-1a2b", Some("172.18.0.1"), "172.18.0.2"),
                route("vmnet8", Some("192.168.64.1"), "192.168.64.2"),
                route("utun5", Some("10.9.0.1"), "10.9.0.2"),
                route("en7", None, "169.254.3.3"),
            ],
        );
        assert!(home.same(&with_bridges), "bridges and tunnels come and go");
        assert!(!home.same(&Networks::of(
            route("en0", Some("192.168.1.1"), "192.168.1.8"),
            [route("en0", Some("192.168.1.1"), "192.168.1.8")]
        )));
    }

    #[test]
    fn a_wall_clock_far_ahead_of_the_monotonic_one_means_the_computer_slept() {
        let tick = WAKE_CHECK;
        assert!(!slept(tick, tick), "a normal tick");
        assert!(!slept(tick + WAKE_GAP, tick), "a jump of exactly the gap");
        assert!(slept(Duration::from_secs(3600), tick), "an hour asleep");
        assert!(!slept(Duration::ZERO, tick), "the wall clock set back");
    }

    /// Admits only the one token the test hands out.
    #[derive(Debug)]
    struct TokenOnly {
        token: String,
        attempts: tokio::sync::mpsc::UnboundedSender<bool>,
    }
    impl iroh_relay::server::AccessControl for TokenOnly {
        async fn on_connect(
            &self,
            request: &iroh_relay::server::ClientRequest,
        ) -> iroh_relay::server::Access {
            let allowed = request
                .auth_token()
                .is_some_and(|token| same_token(&token, &self.token));
            let _ = self.attempts.send(allowed);
            if allowed {
                iroh_relay::server::Access::Allow
            } else {
                iroh_relay::server::Access::Deny {
                    reason: Some("token required".into()),
                }
            }
        }
    }

    /// A relay named both with its credential and bare in `relays` is used with the credential:
    /// checked against a real relay that admits only that credential.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bare_copy_of_an_authenticated_relay_does_not_strip_its_token() -> Result<()> {
        use iroh::Watcher as _;

        let token = crate::crypto::random_hex(32);
        let (attempts, mut received) = tokio::sync::mpsc::unbounded_channel();
        let policy = TokenOnly {
            token: token.clone(),
            attempts,
        };
        let relay = spawn_relay(
            "127.0.0.1:0".parse()?,
            Arc::new(policy),
            None,
            None,
            Default::default(),
        )
        .await?;
        let url = format!("http://{}", relay.addr);
        let config = NetworkConfig {
            bind: Some("127.0.0.1:0".parse()?),
            relays: vec![Relay {
                url: url.clone(),
                token: None,
            }],
            ..Default::default()
        };
        let identity = crate::crypto::LocalIdentity::generate();
        let net = Net::bind(
            &identity.secret_key_hex,
            &config,
            0,
            vec![(relay_url(&url)?, Some(token))],
        )
        .await?;
        let expected = relay_url(&url)?;
        let mut status = net.endpoint.home_relay_status();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if status
                    .get()
                    .iter()
                    .any(|relay| relay.url() == &expected && relay.is_connected())
                {
                    return Ok::<(), anyhow::Error>(());
                }
                status.updated().await.context("endpoint closed")?;
            }
        })
        .await
        .context("the relay never admitted the endpoint with its credential")??;
        let bare = Net::bind(
            &crate::crypto::LocalIdentity::generate().secret_key_hex,
            &config,
            0,
            vec![],
        )
        .await?;
        tokio::time::timeout(Duration::from_secs(15), async {
            while let Some(allowed) = received.recv().await {
                if !allowed {
                    return Ok::<(), anyhow::Error>(());
                }
            }
            Err(anyhow!("relay closed before rejecting the bare endpoint"))
        })
        .await
        .context("the bare endpoint never attempted relay admission")??;
        assert!(
            !bare
                .endpoint
                .home_relay_status()
                .get()
                .iter()
                .any(|relay| relay.is_connected()),
            "the bare endpoint was rejected while the authenticated endpoint connected"
        );
        net.close().await;
        bare.close().await;
        relay.shutdown().await;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn closed_connections_and_one_shot_dials_do_not_leak_cache_entries() -> Result<()> {
        let config = NetworkConfig {
            bind: Some("127.0.0.1:0".parse()?),
            ..Default::default()
        };
        let client_net = Net::bind(
            &crate::crypto::LocalIdentity::generate().secret_key_hex,
            &config,
            0,
            vec![],
        )
        .await?;
        let server_net = Net::bind(
            &crate::crypto::LocalIdentity::generate().secret_key_hex,
            &config,
            0,
            vec![],
        )
        .await?;
        let server_peer = device_id(&server_net.endpoint.id());
        client_net.learn(&server_net.addr()).await;

        let accept_task = tokio::spawn({
            let endpoint = server_net.endpoint.clone();
            async move {
                let mut accepted = Vec::new();
                for _ in 0..3 {
                    if let Some(incoming) = endpoint.accept().await
                        && let Ok(conn) = incoming.await
                    {
                        accepted.push(conn);
                    }
                }
                accepted
            }
        });

        // One-shot SERVICE dial is never cached.
        let service_conn = client_net.connect_once(&server_peer, SERVICE).await?;
        assert_eq!(client_net.cached_connection_count(), 0);
        service_conn.close(0u32.into(), b"done");

        // Cached CLIENT connection is evicted automatically once closed.
        let client_conn = client_net.connect(&server_peer, CLIENT).await?;
        assert_eq!(client_net.cached_connection_count(), 1);
        client_conn.close(0u32.into(), b"session ended");
        tokio::time::timeout(Duration::from_secs(5), async {
            while client_net.cached_connection_count() > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .context("closed CLIENT connection should be reaped from Net.connections")?;

        // Cached SYNC connection + links entry are both removed by forget().
        let _sync_conn = client_net.connect(&server_peer, SYNC).await?;
        assert_eq!(client_net.cached_connection_count(), 1);
        assert!(
            client_net
                .links
                .lock()
                .expect("links")
                .contains_key(&server_net.endpoint.id())
        );
        client_net.forget(&server_peer).await;
        assert_eq!(client_net.cached_connection_count(), 0);
        assert!(
            !client_net
                .links
                .lock()
                .expect("links")
                .contains_key(&server_net.endpoint.id())
        );

        let _ = accept_task.await;
        client_net.close().await;
        server_net.close().await;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn member_relays_prune_on_rotation_forget_and_cap() -> Result<()> {
        let config = NetworkConfig {
            bind: Some("127.0.0.1:0".parse()?),
            ..Default::default()
        };
        let net = Net::bind(
            &crate::crypto::LocalIdentity::generate().secret_key_hex,
            &config,
            0,
            vec![],
        )
        .await?;
        let make_record =
            |id: &crate::crypto::LocalIdentity, url: Option<&str>| -> Result<AddressRecord> {
                let seed = id.seed()?;
                let key = SecretKey::from_bytes(&seed);
                let ep = EndpointAddr::from_parts(key.public(), vec![]);
                Ok(AddressRecord {
                    version: 1,
                    network_id: "net".into(),
                    device_id: device_id(&ep.id),
                    seq: 1,
                    endpoint: ep,
                    gateway_url: None,
                    relay: url.map(str::to_owned),
                })
            };

        let member_a = crate::crypto::LocalIdentity::generate();
        let member_b = crate::crypto::LocalIdentity::generate();
        let url_a1 = relay_url("https://relay-a1.example/")?;
        let url_a2 = relay_url("https://relay-a2.example/")?;

        // Both members share url_a1.
        net.learn_member(&make_record(&member_a, Some(url_a1.as_str()))?)
            .await;
        net.learn_member(&make_record(&member_b, Some(url_a1.as_str()))?)
            .await;
        assert!(net.knows_relay(&url_a1).await);

        // Rotating member_a to url_a2 keeps url_a1 (still used by member_b) and adds url_a2.
        net.learn_member(&make_record(&member_a, Some(url_a2.as_str()))?)
            .await;
        assert!(net.knows_relay(&url_a1).await);
        assert!(net.knows_relay(&url_a2).await);

        // Forgetting member_b removes url_a1; forgetting member_a removes url_a2.
        net.forget(&member_b.device_id()?).await;
        assert!(!net.knows_relay(&url_a1).await);
        assert!(net.knows_relay(&url_a2).await);
        net.forget(&member_a.device_id()?).await;
        assert!(!net.knows_relay(&url_a2).await);

        // Exceeding MAX_MEMBER_RELAYS evicts the oldest member relay.
        let mut urls = Vec::new();
        for i in 0..(MAX_MEMBER_RELAYS + 5) {
            let member = crate::crypto::LocalIdentity::generate();
            let url = relay_url(&format!("https://relay-{i:03}.example/"))?;
            net.learn_member(&make_record(&member, Some(url.as_str()))?)
                .await;
            urls.push(url);
        }
        assert_eq!(net.relays.lock().await.members.len(), MAX_MEMBER_RELAYS);
        assert!(!net.knows_relay(&urls[0]).await);
        assert!(net.knows_relay(urls.last().unwrap()).await);

        net.close().await;
        Ok(())
    }
}
