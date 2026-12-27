//! The public mesh. Every Node holds the signed records of the Nodes it has heard of, spread by
//! gossip and pulled from neighbors, and finds devices, gateways and delivery providers there.
//! A Node first joins through its bootstrap nodes, which are ordinary Nodes too.
use crate::clock::now_ms_u64 as now_ms;
pub mod record;
pub mod table;

use super::{AddressBook, Net, call, device_id, endpoint_id, serve_streams_within};
use anyhow::{Context as _, Result, ensure};
use futures_util::{StreamExt as _, stream::BoxStream, stream::FuturesUnordered};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayUrl, TransportAddr,
    address_lookup::{self, AddressLookup, EndpointData, EndpointInfo, Item},
    endpoint::Connection,
    protocol::{AcceptError, ProtocolHandler, RouterBuilder},
};
use iroh_gossip::{
    Gossip, TopicId,
    api::{Event, GossipReceiver, GossipSender},
};
use record::{Access, MeshRecord, Reachable, Role, SignedMeshRecord};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Digest as _;
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex, OnceLock, Weak},
    time::{Duration, Instant},
};
use table::{Entry, Store, Table, Write};
use tokio::sync::{Notify, watch};
use vibeface_secure::link::{Addr, NodeLink};

pub const DEFAULT_NETWORK: &str = "vibeface";
const MAX_BOOTSTRAP: usize = 16;
const MAX_ADVERTISE: usize = 8;
const MAX_MESSAGE: usize = 4096;
const ANNOUNCE_EVERY: Duration = Duration::from_secs(600);
/// Changes are announced at most this often; tests wait less, their records still dated 30 s
/// apart.
const ANNOUNCE_GAP: Duration = if cfg!(test) {
    Duration::from_millis(100)
} else {
    Duration::from_secs(30)
};
const JOIN_RETRY: Duration = Duration::from_secs(30);
const JOIN_RETRY_MAX: Duration = Duration::from_secs(300);
const PAGE_RECORDS: usize = 2000;
const PAGE_BYTES: usize = 4 << 20;
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);
const ANSWERING: usize = 16;
/// Of those, the ones answered at once for one device, so a single neighbor cannot hold all.
const ANSWERING_PER_PEER: usize = 4;
/// Below this many neighbors a Node joins the bootstrap nodes it lacks again. A join displaces
/// one of the bootstrap node's at most 5 neighbors, so well-connected Nodes leave it alone.
const FEW_NEIGHBORS: usize = 3;
const LOOKUP_BUDGET: Duration = Duration::from_secs(8);
const LOOKUP_NEIGHBORS: usize = 3;
/// Remembered Nodes tried when joining again, besides the bootstrap nodes.
const CANDIDATES: usize = 8;
const GATEWAYS: usize = 16;
/// Only the most recently seen gateways are checked.
const GATEWAY_CHECKS: usize = 32;
const GATEWAY_OK_FOR: Duration = Duration::from_secs(1800);
const GATEWAY_FAILED_FOR: Duration = Duration::from_secs(300);
/// A gateway check resolves, connects and reads `/api/info` within this, at most 16 KiB of it.
const GATEWAY_TIMEOUT: Duration = Duration::from_secs(5);
const GATEWAY_INFO_BYTES: usize = 16 * 1024;
const DIGEST_EVERY: Duration = Duration::from_secs(10);
const LOOKUPS_PER_SECOND: u32 = 5;
/// A device's relay probes are answered once a minute; tests wait less.
const PROBE_EVERY: Duration = if cfg!(test) {
    Duration::from_secs(1)
} else {
    Duration::from_secs(60)
};
/// Records of devices not held yet that one neighbor's deliveries may add, per second and at
/// once, and all gossip together too: gossip forwards records before any Node checks them, so
/// who delivers one says nothing of who made it. Records of the personal network's Nodes and
/// the bootstrap nodes, and pages pulled from them, are not limited.
const NEW_RECORDS_PER_SECOND: f64 = 20.0;
const NEW_RECORDS_BURST: f64 = 200.0;
/// Digest pages answered to every device together, per second and at once, so devices taking
/// turns cannot keep this Node sending pages of up to 4 MiB.
const PAGES_PER_SECOND: f64 = 4.0;
const PAGES_BURST: f64 = 32.0;
/// Changes to the table are written to `mesh.sqlite3` together, this long after the first.
const WRITE_WINDOW: Duration = Duration::from_millis(200);
/// The largest exchange request; a digest's filter takes most of it.
const MAX_REQUEST: usize = 96 * 1024;
const MAX_FILTER: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeshConfig {
    /// Off in `default()`, so fixtures stay offline; `init` turns it on.
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_network")]
    pub network: String,
    /// The Nodes this one joins through first, each a node link
    /// `vibeface://node/<device-id>?addr=<host>:<UDP-port>&relay=<URL>` naming an address, a
    /// relay or both.
    #[serde(default)]
    pub bootstrap: Vec<String>,
    /// Use gateways and relays on private and loopback addresses, as a LAN group or test does.
    #[serde(default)]
    pub allow_private: bool,
    /// UDP addresses others reach this Node at that its interfaces do not show, such as a cloud
    /// host's public address in front of a container. They go first in the mesh record and the
    /// node link.
    #[serde(default)]
    pub advertise: Vec<SocketAddr>,
}

fn default_network() -> String {
    DEFAULT_NETWORK.into()
}

impl Default for MeshConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            network: default_network(),
            bootstrap: vec![],
            allow_private: false,
            advertise: vec![],
        }
    }
}

impl MeshConfig {
    pub fn validate(&self) -> Result<()> {
        record::valid_network(&self.network)?;
        ensure!(
            self.bootstrap.len() <= MAX_BOOTSTRAP,
            "at most {MAX_BOOTSTRAP} bootstrap nodes"
        );
        let mut seen = HashSet::new();
        for value in &self.bootstrap {
            ensure!(
                seen.insert(bootstrap_link(value)?.id),
                "a bootstrap node is listed once"
            );
        }
        ensure!(
            self.advertise.len() <= MAX_ADVERTISE,
            "at most {MAX_ADVERTISE} advertised addresses"
        );
        let mut seen = HashSet::new();
        for address in &self.advertise {
            ensure!(
                !address.ip().is_unspecified() && address.port() != 0,
                "an advertised address names a host and a UDP port: {address}"
            );
            ensure!(seen.insert(address), "an advertised address is listed once");
        }
        Ok(())
    }

    /// The public mesh through the default bootstrap node, as `init` sets up.
    pub fn public() -> Result<Self> {
        Ok(Self {
            enabled: true,
            bootstrap: vec![default_bootstrap()?],
            ..Self::default()
        })
    }

    /// Takes out `remove`, each a node link or a device ID, and adds `add` in place of any
    /// listed node of the same device; the result is checked as `init` checks it.
    pub fn edit_bootstrap(&mut self, add: &[String], remove: &[String]) -> Result<()> {
        let listed = |list: &[String], id: [u8; 32]| {
            list.iter()
                .position(|value| bootstrap_link(value).is_ok_and(|node| node.id == id))
        };
        for value in remove {
            let id = match value.starts_with("vibeface://") {
                true => bootstrap_link(value)?.id,
                false => *endpoint_id(value)?.as_bytes(),
            };
            let at = listed(&self.bootstrap, id)
                .with_context(|| format!("{value} is not a bootstrap node"))?;
            self.bootstrap.remove(at);
        }
        for value in add {
            let id = bootstrap_link(value)?.id;
            if let Some(at) = listed(&self.bootstrap, id) {
                self.bootstrap.remove(at);
            }
            self.bootstrap.push(value.clone());
        }
        self.validate()
    }
}

#[derive(Deserialize)]
struct Anchor {
    issuer: String,
    udp_host: String,
    udp_port: u16,
    gateway_url: String,
    relay_url: String,
}

fn anchor() -> Result<Anchor> {
    Ok(serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../config/public-bootstrap.json"
    )))?)
}

/// The default bootstrap node: the official public Node `config/public-bootstrap.json` pins.
pub fn default_bootstrap() -> Result<String> {
    let anchor = anchor()?;
    let host = match anchor.udp_host.parse::<std::net::Ipv6Addr>() {
        Ok(_) => format!("[{}]", anchor.udp_host),
        Err(_) => anchor.udp_host,
    };
    let link = NodeLink::new(
        &anchor.issuer,
        vec![Addr::parse(&format!("{host}:{}", anchor.udp_port))?],
        Some(anchor.relay_url),
    )?
    .to_string();
    bootstrap_link(&link).context("invalid config/public-bootstrap.json")?;
    Ok(link)
}

/// The default bootstrap node's device ID.
pub fn default_bootstrap_id() -> Result<String> {
    Ok(anchor()?.issuer)
}

/// The default official public gateway URL `config/public-bootstrap.json` pins.
pub fn default_gateway() -> Result<String> {
    Ok(anchor()?.gateway_url)
}

/// A bootstrap node: a node link naming where to dial it. Its relay stays in the relay map, as
/// the members' relays do.
pub fn bootstrap_link(value: &str) -> Result<NodeLink> {
    let link = NodeLink::parse(value)?;
    ensure!(
        link.has_hints(),
        "a bootstrap node link needs an addr or a relay"
    );
    if let Some(relay) = &link.relay {
        super::relay_url(relay)?;
    }
    Ok(link)
}

pub fn gossip_alpn(network: &str) -> Vec<u8> {
    format!("vibeface/mesh-gossip/{network}/1").into_bytes()
}

pub fn exchange_alpn(network: &str) -> Vec<u8> {
    format!("vibeface/mesh/{network}/1").into_bytes()
}

fn topic(network: &str) -> TopicId {
    let mut hash = sha2::Sha256::new();
    hash.update(b"vibeface:mesh:v1:");
    hash.update(network.as_bytes());
    TopicId::from_bytes(hash.finalize().into())
}

/// Whether `url` names a host outside private and loopback networks, judging names by their
/// form alone.
pub fn public_host(url: &reqwest::Url) -> bool {
    let host = url
        .host_str()
        .unwrap_or_default()
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => crate::fetch::public(ip),
        Err(_) => !host.is_empty() && host != "localhost" && !host.ends_with(".localhost"),
    }
}

/// Where `record` says its device is. A relay on a private host is left out unless allowed.
pub fn record_addr(record: &MeshRecord, allow_private: bool) -> Result<EndpointAddr> {
    let relay = record
        .relay_url
        .as_deref()
        .and_then(|url| super::relay_url(url).ok())
        .filter(|url| allow_private || public_host(url));
    Ok(EndpointAddr::from_parts(
        endpoint_id(&record.device_id)?,
        record
            .addrs
            .iter()
            .copied()
            .map(TransportAddr::Ip)
            .chain(relay.map(TransportAddr::Relay)),
    ))
}

/// The remembered Nodes worth joining again: publicly reachable ones, or any with an address on
/// a private mesh, online first and then most recently seen.
fn recent<'a>(table: &'a Table, own: &str, allow_private: bool) -> Vec<&'a Entry> {
    let known: Vec<&Entry> = table
        .entries()
        .filter(|entry| {
            entry.record.device_id != own
                && (entry.record.reachable == Reachable::Public
                    || (allow_private && !entry.record.addrs.is_empty()))
        })
        .collect();
    prioritize_online(known, now_ms())
}

fn prioritize_online(mut entries: Vec<&Entry>, now_ms: u64) -> Vec<&Entry> {
    entries.sort_by_key(|entry| (!entry.online(now_ms), Reverse(entry.last_seen_ms)));
    entries.truncate(CANDIDATES);
    entries
}

/// The `peers` that are not `neighbors`.
fn absent(peers: Vec<EndpointId>, neighbors: &HashSet<EndpointId>) -> Vec<EndpointId> {
    peers
        .into_iter()
        .filter(|peer| !neighbors.contains(peer))
        .collect()
}

/// Whether a current record in `entries` offers `url` as a relay open to any device.
pub fn open_relay<'a>(entries: impl IntoIterator<Item = &'a Entry>, url: &RelayUrl) -> bool {
    let now = now_ms();
    entries.into_iter().any(|entry| {
        entry.online(now)
            && entry.record.roles.iter().any(|role| {
                matches!(role, Role::Relay { url: offered, access: Access::Open, .. }
                    if super::relay_url(offered).is_ok_and(|offered| offered == *url))
            })
    })
}

/// An exchange request, read straight from a frame of at most [`MAX_REQUEST`] bytes.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// The records held here that the asker's filter lacks, a page at a time.
    Digest { have: Have },
    /// A device's current record.
    Lookup { device_id: String },
    /// Check a relay from here, as a device elsewhere would use it.
    ProbeRelay { url: String },
}

/// A Bloom filter of the records a Node holds, each a device and its `seq`, so a digest
/// request stays small however many it holds. A record the filter wrongly claims is missed in
/// this pull; the next one, with another seed, or the device's next announcement brings it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Have {
    seed: u64,
    hashes: u8,
    /// The filter's bits, base64url.
    bits: String,
}

impl Have {
    /// A filter of `held` with about 16 bits a record, at most [`MAX_FILTER`] bytes.
    pub fn new(held: &[(String, u64)]) -> Self {
        let bytes = (held.len() * 2).clamp(8, MAX_FILTER);
        let bits_per_record = (bytes * 8) as f64 / held.len().max(1) as f64;
        let hashes = (bits_per_record * std::f64::consts::LN_2)
            .round()
            .clamp(1.0, 8.0) as u8;
        let mut have = Self {
            seed: rand::random(),
            hashes,
            bits: String::new(),
        };
        let mut bits = vec![0u8; bytes];
        for (device, seq) in held {
            for index in have.indexes(bits.len() * 8, device, *seq) {
                bits[index / 8] |= 1 << (index % 8);
            }
        }
        have.bits = base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, bits);
        have
    }

    fn indexes(&self, len: usize, device: &str, seq: u64) -> impl Iterator<Item = usize> {
        let mut hash = sha2::Sha256::new();
        hash.update(self.seed.to_le_bytes());
        hash.update(device.as_bytes());
        hash.update(seq.to_le_bytes());
        let hash = hash.finalize();
        let first = u64::from_le_bytes(hash[..8].try_into().expect("8 bytes"));
        let step = u64::from_le_bytes(hash[8..16].try_into().expect("8 bytes")) | 1;
        (0..u64::from(self.hashes))
            .map(move |i| (first.wrapping_add(i.wrapping_mul(step)) % len as u64) as usize)
    }

    /// Whether the asker holds `seq` of `device`, as the filter says.
    fn contains(&self, bits: &[u8], device: &str, seq: u64) -> bool {
        !bits.is_empty()
            && self
                .indexes(bits.len() * 8, device, seq)
                .all(|index| bits[index / 8] & (1 << (index % 8)) != 0)
    }

    fn open(&self) -> Result<Vec<u8>> {
        ensure!(
            (1..=16).contains(&self.hashes),
            "a mesh digest filter takes 1 to 16 hashes"
        );
        let bits = base64::Engine::decode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            &self.bits,
        )
        .context("invalid mesh digest filter")?;
        ensure!(
            bits.len() <= MAX_FILTER,
            "the mesh digest filter is too large"
        );
        Ok(bits)
    }
}

/// One exchange request over a connection of its own.
async fn exchange(
    endpoint: &Endpoint,
    addr: impl Into<EndpointAddr>,
    alpn: &[u8],
    request: &impl Serialize,
) -> Result<Value> {
    let request = serde_json::to_value(request)?;
    tokio::time::timeout(EXCHANGE_TIMEOUT, async {
        let connection = endpoint.connect(addr, alpn).await?;
        let reply = call(&connection, &request).await;
        connection.close(0u32.into(), b"done");
        reply
    })
    .await
    .context("mesh peer did not answer in time")?
}

/// Opens a `lookup` answer for `device`.
fn found(reply: &Value, network: &str, device: &str) -> Option<SignedMeshRecord> {
    let signed: SignedMeshRecord = serde_json::from_value(reply["record"].clone()).ok()?;
    let record = signed.open(network, now_ms()).ok()?;
    (record.device_id == device).then_some(signed)
}

#[derive(Default)]
struct Limit {
    digest_at: Option<Instant>,
    /// The last digest answer had more pages; the next page is not limited.
    more: bool,
    lookups: (Option<Instant>, u32),
    probe_at: Option<Instant>,
}

/// Where records came from.
#[derive(Clone, Copy)]
enum Delivery {
    /// The answer to a lookup this Node made.
    Asked,
    /// A page this Node pulled from the peer.
    Pulled(EndpointId),
    /// Gossip the neighbor forwarded, whoever made it.
    Gossip(EndpointId),
}

/// How many records of devices not held yet one neighbor may still deliver.
struct Bucket {
    tokens: f64,
    at: Instant,
    rate: f64,
    burst: f64,
    /// When dropping this neighbor's records was last logged.
    logged_at: Option<Instant>,
}

impl Bucket {
    fn new() -> Self {
        Self::with(NEW_RECORDS_PER_SECOND, NEW_RECORDS_BURST)
    }

    fn with(rate: f64, burst: f64) -> Self {
        Self {
            tokens: burst,
            at: Instant::now(),
            rate,
            burst,
            logged_at: None,
        }
    }

    fn take(&mut self) -> bool {
        let now = Instant::now();
        self.tokens =
            (self.tokens + now.duration_since(self.at).as_secs_f64() * self.rate).min(self.burst);
        self.at = now;
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
}

type GatewayChecks = HashMap<(String, String), (bool, Instant)>;

#[derive(Default)]
struct Tasks {
    closed: bool,
    set: tokio::task::JoinSet<()>,
}

#[derive(Clone)]
struct BootstrapNode {
    link: NodeLink,
    dns: HashMap<usize, Vec<SocketAddr>>,
}

#[derive(Clone, Default)]
struct Bootstrap {
    nodes: Vec<BootstrapNode>,
    revision: u64,
}

impl Bootstrap {
    fn configure(&mut self, links: &[String], lookup: &AddressBook) {
        self.revision += 1;
        let mut keep = HashSet::new();
        self.nodes = links
            .iter()
            .filter_map(|value| bootstrap_link(value).ok())
            .map(|link| {
                let dns = self
                    .nodes
                    .iter_mut()
                    .find(|node| node.link == link)
                    .map(|node| {
                        keep.insert(link.id);
                        std::mem::take(&mut node.dns)
                    })
                    .unwrap_or_default();
                BootstrapNode { link, dns }
            })
            .collect();
        // Connected nodes may not refresh for a long time. Retire edited hints now.
        lookup.retain_bootstrap(|id| keep.contains(id.as_bytes()));
    }

    fn hints(&self, own: EndpointId) -> Vec<EndpointAddr> {
        self.nodes
            .iter()
            .filter(|node| node.link.id != *own.as_bytes())
            .filter_map(|node| super::link_hints(&node.link, &node.dns).ok())
            .collect()
    }

    async fn resolve(&mut self, own: EndpointId) -> Vec<EndpointAddr> {
        for node in &mut self.nodes {
            if node.link.id != *own.as_bytes() {
                super::refresh_dns(&node.link, &mut node.dns).await;
            }
        }
        self.hints(own)
    }

    fn publish(
        &mut self,
        snapshot: Self,
        lookup: &AddressBook,
        peers: Vec<EndpointAddr>,
    ) -> Vec<EndpointId> {
        if self.revision != snapshot.revision {
            return vec![];
        }
        *self = snapshot;
        lookup.publish_bootstrap(peers)
    }
}

pub struct Mesh {
    pub network: String,
    device_id: String,
    allow_private: bool,
    advertise: Vec<SocketAddr>,
    endpoint: Endpoint,
    /// The Net's address book, where bootstrap nodes' addresses go.
    lookup: Arc<AddressBook>,
    gossip: Gossip,
    sender: OnceLock<GossipSender>,
    gossip_alpn: Vec<u8>,
    exchange_alpn: Vec<u8>,
    table: Mutex<Table>,
    /// Writes the table's changes, which wait in `pending` until the writer takes them.
    store: Mutex<Store>,
    pending: Mutex<Vec<Write>>,
    written: Notify,
    changes: watch::Sender<u64>,
    roles: Mutex<Vec<Role>>,
    bootstrap: Mutex<Bootstrap>,
    /// The personal network's other Nodes.
    members: Mutex<Vec<String>>,
    neighbors: Mutex<HashSet<EndpointId>>,
    pulling: Mutex<HashSet<EndpointId>>,
    buckets: Mutex<HashMap<EndpointId, Bucket>>,
    /// New records all gossip together may still add.
    gossip_bucket: Mutex<Bucket>,
    /// Asks the announcer to check this Node's record.
    wake: Notify,
    /// The next announcement goes out without waiting for `ANNOUNCE_GAP`.
    urgent: std::sync::atomic::AtomicBool,
    /// Asks `rejoin` to join again now.
    regain: Notify,
    refresh_bootstrap: Notify,
    limits: Mutex<HashMap<EndpointId, Limit>>,
    /// Digest pages answered to every device together.
    pages: Mutex<Bucket>,
    /// Exchange requests answered at once from every device together, each within 30 s, so
    /// pages nobody reads hold at most these permits' worth of memory.
    answering: Arc<tokio::sync::Semaphore>,
    /// Each connected device's share of `answering`, dropped with its last connection.
    answering_peers: super::PeerQuotas<ANSWERING_PER_PEER>,
    gateway_checks: Mutex<GatewayChecks>,
    tasks: tokio::sync::Mutex<Tasks>,
}

impl std::fmt::Debug for Mesh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Mesh({})", self.network)
    }
}

impl Mesh {
    /// Joins `config.network` on `net`'s endpoint with the records `db` holds. The caller's
    /// router accepts the mesh protocols through [`Mesh::accept`].
    pub async fn start(net: &Net, config: &MeshConfig, db: &Path) -> Result<Arc<Self>> {
        config.validate()?;
        let endpoint = net.endpoint.clone();
        let own = device_id(&endpoint.id());
        let (table, store) = Table::open(db, &own, &config.network, now_ms())?;
        // Both gossip and Mesh register permanent lookups. Resolve DNS before either registration.
        let mut bootstrap = Bootstrap::default();
        bootstrap.configure(&config.bootstrap, &net.lookup);
        let resolved = bootstrap.resolve(endpoint.id()).await;
        let gossip_alpn = gossip_alpn(&config.network);
        let gossip = Gossip::builder()
            .max_message_size(MAX_MESSAGE)
            .alpn(&gossip_alpn)
            .spawn(endpoint.clone());
        let mesh = Arc::new(Self {
            network: config.network.clone(),
            device_id: own,
            allow_private: config.allow_private,
            advertise: config.advertise.clone(),
            endpoint: endpoint.clone(),
            lookup: net.lookup.clone(),
            gossip,
            sender: OnceLock::new(),
            gossip_alpn,
            exchange_alpn: exchange_alpn(&config.network),
            table: Mutex::new(table),
            store: Mutex::new(store),
            pending: Mutex::new(vec![]),
            written: Notify::new(),
            changes: watch::Sender::new(0),
            roles: Mutex::new(vec![]),
            bootstrap: Mutex::new(bootstrap),
            members: Mutex::new(vec![]),
            neighbors: Mutex::new(HashSet::new()),
            pulling: Mutex::new(HashSet::new()),
            buckets: Mutex::new(HashMap::new()),
            gossip_bucket: Mutex::new(Bucket::new()),
            wake: Notify::new(),
            urgent: Default::default(),
            regain: Notify::new(),
            refresh_bootstrap: Notify::new(),
            limits: Mutex::new(HashMap::new()),
            pages: Mutex::new(Bucket::with(PAGES_PER_SECOND, PAGES_BURST)),
            answering: Arc::new(tokio::sync::Semaphore::new(ANSWERING)),
            answering_peers: Default::default(),
            gateway_checks: Mutex::new(HashMap::new()),
            tasks: Default::default(),
        });
        mesh.protect();
        endpoint
            .address_lookup()?
            .add(Lookup(Arc::downgrade(&mesh)));
        let peers = mesh.lookup.publish_bootstrap(resolved);
        let candidates = mesh.candidates(peers);
        // The first send to a fresh local channel must not yield after installing the lookups.
        let subscription = mesh.gossip.subscribe(topic(&mesh.network), candidates);
        let (sender, receiver) = match tokio::task::unconstrained(subscription).await {
            Ok(topic) => topic.split(),
            Err(error) => {
                mesh.lookup.retain_bootstrap(|_| false);
                return Err(error.into());
            }
        };
        let _ = mesh.sender.set(sender);
        {
            let mut tasks = mesh.tasks.try_lock().expect("new mesh");
            tasks.set.spawn(mesh.clone().events(receiver));
            tasks.set.spawn(mesh.clone().announcer());
            tasks.set.spawn(mesh.clone().rejoin());
            tasks.set.spawn(mesh.clone().writer());
        }
        Ok(mesh)
    }

    /// Adds the gossip and exchange protocols to `router`.
    pub fn accept(self: &Arc<Self>, router: RouterBuilder) -> RouterBuilder {
        router
            .accept(&self.gossip_alpn, self.gossip.clone())
            .accept(&self.exchange_alpn, Exchange(Arc::downgrade(self)))
    }

    /// Stops gossip and the mesh's tasks, which hold it until then, and writes what is pending.
    pub async fn close(&self) {
        let mut tasks = self.tasks.lock().await;
        tasks.closed = true;
        tasks.set.shutdown().await;
        let _ = self.gossip.shutdown().await;
        self.flush();
    }

    /// Queues `writes` before the caller releases the table lock.
    fn queue(&self, writes: Vec<Write>) {
        if !writes.is_empty() {
            self.pending.lock().expect("mesh writes").extend(writes);
            self.written.notify_one();
        }
    }

    /// Writes the pending changes in one transaction, without holding the table.
    fn flush(&self) {
        let mut store = self.store.lock().expect("mesh store");
        let writes = std::mem::take(&mut *self.pending.lock().expect("mesh writes"));
        if let Err(error) = store.apply(writes) {
            tracing::warn!(event = "mesh.table_failed", %error);
        }
    }

    /// Writes the table's changes a short while after the first of them.
    async fn writer(self: Arc<Self>) {
        let mut cleanup = tokio::time::interval(Duration::from_secs(10));
        cleanup.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = self.written.notified() => {
                    tokio::time::sleep(WRITE_WINDOW).await;
                    self.flush();
                }
                _ = cleanup.tick() => {
                    forget_idle(&self.limits, &self.buckets, &self.gateway_checks, Instant::now());
                    let mut tasks = self.tasks.lock().await;
                    while tasks.set.try_join_next().is_some() {}
                }
            }
        }
    }

    /// Protects the records of the personal network's Nodes and the bootstrap nodes from being
    /// dropped by a full table.
    fn protect(&self) {
        let mut devices: HashSet<String> = self
            .members
            .lock()
            .expect("mesh members")
            .iter()
            .cloned()
            .collect();
        devices.extend(
            self.bootstrap
                .lock()
                .expect("mesh bootstrap")
                .nodes
                .iter()
                .map(|node| node.link.device_id()),
        );
        self.table
            .lock()
            .expect("mesh table")
            .set_protected(devices);
    }

    /// The relays of the bootstrap nodes: each link's relay, and the open relays a bootstrap
    /// node's record announces. They stay in the relay map like the members' relays.
    pub fn bootstrap_relays(&self) -> Vec<RelayUrl> {
        let links: Vec<NodeLink> = self
            .bootstrap
            .lock()
            .expect("mesh bootstrap")
            .nodes
            .iter()
            .map(|node| node.link.clone())
            .collect();
        let mut relays: Vec<RelayUrl> = links
            .iter()
            .filter_map(|link| super::relay_url(link.relay.as_deref()?).ok())
            .collect();
        let now = now_ms();
        let table = self.table.lock().expect("mesh table");
        for link in &links {
            let Some(entry) = table
                .get(&link.device_id())
                .filter(|entry| entry.online(now))
            else {
                continue;
            };
            relays.extend(entry.record.roles.iter().filter_map(|role| {
                match role {
                    Role::Relay {
                        url,
                        access: Access::Open,
                        ..
                    } => super::relay_url(url)
                        .ok()
                        .filter(|url| self.allow_private || public_host(url)),
                    _ => None,
                }
            }));
        }
        relays.sort();
        relays.dedup();
        relays
    }

    /// Counts up each time the records change.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// The records that have not expired, this Node's own included.
    pub fn records(&self) -> Vec<Entry> {
        let now = now_ms();
        self.table
            .lock()
            .expect("mesh table")
            .online(now)
            .cloned()
            .collect()
    }

    /// The records held, expired ones too.
    pub fn table(&self) -> std::sync::MutexGuard<'_, Table> {
        self.table.lock().expect("mesh table")
    }

    pub fn neighbors(&self) -> Vec<String> {
        self.neighbors
            .lock()
            .expect("mesh neighbors")
            .iter()
            .map(device_id)
            .collect()
    }

    /// The records that have not expired and the neighbors.
    pub fn counts(&self) -> (usize, usize) {
        let records = self
            .table
            .lock()
            .expect("mesh table")
            .online(now_ms())
            .count();
        (
            records,
            self.neighbors.lock().expect("mesh neighbors").len(),
        )
    }

    /// The roles this Node announces; a change goes out within 30 s.
    pub fn set_roles(&self, roles: Vec<Role>) {
        let mut current = self.roles.lock().expect("mesh roles");
        if *current != roles {
            *current = roles;
            self.wake.notify_one();
        }
    }

    pub async fn set_bootstrap(&self, bootstrap: Vec<String>) {
        let (peers, needs_dns) = {
            let mut state = self.bootstrap.lock().expect("mesh bootstrap");
            state.configure(&bootstrap, &self.lookup);
            let peers = self
                .lookup
                .publish_bootstrap(state.hints(self.endpoint.id()));
            let needs_dns = state.nodes.iter().any(|node| {
                node.link
                    .addrs
                    .iter()
                    .any(|addr| matches!(addr.host, super::Host::Name(_)))
            });
            (peers, needs_dns)
        };
        self.protect();
        // DNS must not hold the maintenance reply open after the configuration is saved.
        if needs_dns {
            self.refresh_bootstrap.notify_one();
        } else if self.neighbors.lock().expect("mesh neighbors").is_empty() {
            self.join(self.candidates(peers)).await;
        }
    }

    /// Joins through the personal network's other Nodes, `device_ids`, whose records a full
    /// table keeps and whose deliveries are not limited.
    pub async fn join_peers(&self, device_ids: &[String]) {
        *self.members.lock().expect("mesh members") = device_ids.to_vec();
        self.protect();
        let peers = device_ids
            .iter()
            .filter_map(|device| endpoint_id(device).ok())
            .collect();
        self.join(peers).await;
    }

    async fn join(&self, peers: Vec<EndpointId>) {
        if let Some(sender) = self.sender.get()
            && !peers.is_empty()
            && let Err(error) = sender.join_peers(peers).await
        {
            tracing::debug!(event = "mesh.join_failed", %error);
        }
    }

    /// After a network change the neighbors may be gone without gossip noticing yet, and this
    /// Node's record may name dead addresses: join and announce again now, past the waits.
    pub fn network_changed(&self) {
        self.urgent
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.wake.notify_one();
        self.regain.notify_one();
    }

    /// One exchange request to `device`, a neighbor or any Node this endpoint reaches.
    pub async fn request(&self, device: &str, request: &impl Serialize) -> Result<Value> {
        exchange(
            &self.endpoint,
            endpoint_id(device)?,
            &self.exchange_alpn,
            request,
        )
        .await
    }

    /// `device`'s current record: the one held, else one a neighbor holds, within 8 s.
    pub async fn find(&self, device: &str) -> Option<MeshRecord> {
        let now = now_ms();
        if let Some(entry) = self
            .table
            .lock()
            .expect("mesh table")
            .get(device)
            .filter(|entry| entry.online(now))
        {
            return Some(entry.record.clone());
        }
        self.ask_neighbors(device).await
    }

    /// Verified gateways of devices other than this Node and `exclude`, most recently seen
    /// first. Each answers `/api/info` as its device; results are kept 30 min, failures 5 min.
    pub async fn gateways(&self, exclude: &[String]) -> Vec<(String, String)> {
        let now = now_ms();
        let mut candidates: Vec<(u64, String, String)> = self
            .table
            .lock()
            .expect("mesh table")
            .online(now)
            .filter(|entry| {
                entry.record.device_id != self.device_id
                    && !exclude.contains(&entry.record.device_id)
            })
            .flat_map(|entry| {
                entry.record.roles.iter().filter_map(|role| match role {
                    Role::Gateway { url } => Some((
                        entry.last_seen_ms,
                        entry.record.device_id.clone(),
                        url.clone(),
                    )),
                    _ => None,
                })
            })
            .collect();
        candidates.sort_by_key(|(seen, _, _)| Reverse(*seen));
        candidates.truncate(GATEWAY_CHECKS);
        let checks = futures_util::future::join_all(
            candidates
                .iter()
                .map(|(_, device, url)| self.gateway_ok(device, url)),
        )
        .await;
        candidates
            .into_iter()
            .zip(checks)
            .filter(|(_, ok)| *ok)
            .map(|((_, device, url), _)| (device, url))
            .take(GATEWAYS)
            .collect()
    }

    /// `device`'s gateway, when its online record names one that answers as it.
    pub async fn gateway_of(&self, device: &str) -> Option<String> {
        let url = self
            .table
            .lock()
            .expect("mesh table")
            .get(device)
            .filter(|entry| entry.online(now_ms()))
            .and_then(|entry| {
                entry.record.roles.iter().find_map(|role| match role {
                    Role::Gateway { url } => Some(url.clone()),
                    _ => None,
                })
            })?;
        self.gateway_ok(device, &url).await.then_some(url)
    }

    async fn gateway_ok(&self, device: &str, url: &str) -> bool {
        let key = (device.to_owned(), url.to_owned());
        if let Some((ok, at)) = self
            .gateway_checks
            .lock()
            .expect("gateway checks")
            .get(&key)
            && at.elapsed() < gateway_ttl(*ok)
        {
            return *ok;
        }
        let ok = match verify_gateway(url, device, self.allow_private).await {
            Ok(()) => true,
            Err(error) => {
                tracing::debug!(event = "mesh.gateway_unverified", %url, %error);
                false
            }
        };
        self.gateway_checks
            .lock()
            .expect("gateway checks")
            .insert(key, (ok, Instant::now()));
        ok
    }

    /// Takes `records` as `delivery` brought them. Records of devices not held yet, other than
    /// the personal network's Nodes and the bootstrap nodes, come in at most 20 a second, 200 at
    /// once, from each neighbor and from all gossip together; a lookup's answer and a page pulled
    /// from a member or bootstrap node are not limited. Returns the records accepted and whether
    /// any were dropped for that.
    fn accept_records(
        &self,
        records: Vec<SignedMeshRecord>,
        delivery: Delivery,
    ) -> (Vec<MeshRecord>, bool) {
        let mut limited = false;
        let accepted = {
            let mut table = self.table.lock().expect("mesh table");
            let from = match delivery {
                Delivery::Asked => None,
                Delivery::Pulled(peer) if table.is_protected(&device_id(&peer)) => None,
                Delivery::Pulled(peer) | Delivery::Gossip(peer) => Some(peer),
            };
            let mut buckets = self.buckets.lock().expect("mesh buckets");
            let mut gossip = matches!(delivery, Delivery::Gossip(_))
                .then(|| self.gossip_bucket.lock().expect("mesh gossip bucket"));
            let mut bucket = from.map(|peer| buckets.entry(peer).or_insert_with(Bucket::new));
            let admit = |_: &MeshRecord| {
                let admitted = bucket.as_mut().is_none_or(|bucket| bucket.take())
                    && gossip.as_mut().is_none_or(|bucket| bucket.take());
                limited |= !admitted;
                admitted
            };
            let (accepted, writes) = table.insert(records, now_ms(), admit);
            if limited
                && let Some(bucket) = bucket
                && bucket
                    .logged_at
                    .is_none_or(|at| at.elapsed() >= Duration::from_secs(60))
            {
                bucket.logged_at = Some(Instant::now());
                tracing::debug!(
                    event = "mesh.records_limited",
                    peer = %from.map(|peer| peer.fmt_short().to_string()).unwrap_or_default(),
                    "dropped new records past a neighbor's limit"
                );
            }
            self.queue(writes);
            accepted
        };
        if !accepted.is_empty() {
            self.changes.send_modify(|generation| *generation += 1);
        }
        (accepted, limited)
    }

    /// The remembered Nodes and the bootstrap nodes, whose addresses go to the address book.
    fn candidates(&self, bootstrap: Vec<EndpointId>) -> Vec<EndpointId> {
        let mut peers: Vec<EndpointId> = {
            let table = self.table.lock().expect("mesh table");
            recent(&table, &self.device_id, self.allow_private)
                .into_iter()
                .filter_map(|entry| endpoint_id(&entry.record.device_id).ok())
                .collect()
        };
        for peer in bootstrap {
            if !peers.contains(&peer) {
                peers.push(peer);
            }
        }
        peers
    }

    /// The bootstrap nodes other than this one, whose addresses go to the address book.
    async fn bootstrap_peers(&self) -> Vec<EndpointId> {
        let mut snapshot = {
            let mut state = self.bootstrap.lock().expect("mesh bootstrap");
            state.revision += 1;
            state.clone()
        };
        let peers = snapshot.resolve(self.endpoint.id()).await;
        self.bootstrap
            .lock()
            .expect("mesh bootstrap")
            .publish(snapshot, &self.lookup, peers)
    }

    async fn events(self: Arc<Self>, mut receiver: GossipReceiver) {
        while let Some(event) = receiver.next().await {
            match event {
                Ok(Event::NeighborUp(peer)) => {
                    let (new, first) = {
                        let mut neighbors = self.neighbors.lock().expect("mesh neighbors");
                        let new = neighbors.insert(peer);
                        (new, neighbors.len() == 1)
                    };
                    if new {
                        tracing::info!(event = "mesh.neighbor_up", peer = %peer.fmt_short(), "a mesh neighbor connected");
                    }
                    // What was announced with no neighbor reached nobody.
                    if first {
                        let own = self
                            .table
                            .lock()
                            .expect("mesh table")
                            .get(&self.device_id)
                            .map(|entry| entry.signed.clone());
                        if let Some(own) = own {
                            self.broadcast(&own).await;
                        }
                    }
                    self.spawn_pull(peer).await;
                }
                Ok(Event::NeighborDown(peer)) => {
                    self.neighbors.lock().expect("mesh neighbors").remove(&peer);
                    tracing::info!(event = "mesh.neighbor_down", peer = %peer.fmt_short(), "a mesh neighbor disconnected");
                }
                Ok(Event::Received(message)) => {
                    if let Ok(signed) = serde_json::from_slice(&message.content) {
                        self.accept_records(vec![signed], Delivery::Gossip(message.delivered_from));
                    }
                }
                Ok(Event::Lagged) => {
                    tracing::warn!(event = "mesh.lagged", "mesh events were dropped");
                    let peer = self
                        .neighbors
                        .lock()
                        .expect("mesh neighbors")
                        .iter()
                        .next()
                        .copied();
                    if let Some(peer) = peer {
                        self.spawn_pull(peer).await;
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(event = "mesh.gossip_closed", %error);
                    return;
                }
            }
        }
    }

    async fn spawn_pull(self: &Arc<Self>, peer: EndpointId) {
        let mut tasks = self.tasks.lock().await;
        if tasks.closed {
            return;
        }
        while tasks.set.try_join_next().is_some() {}
        if !self.pulling.lock().expect("mesh pulls").insert(peer) {
            return;
        }
        struct Pulling(Arc<Mesh>, EndpointId);
        impl Drop for Pulling {
            fn drop(&mut self) {
                if let Ok(mut pulling) = self.0.pulling.lock() {
                    pulling.remove(&self.1);
                }
            }
        }
        // Register the guard before spawning so even an unpolled task releases its peer.
        let pulling = Pulling(self.clone(), peer);
        tasks.set.spawn(async move {
            if let Err(error) = pulling.0.pull(pulling.1).await {
                tracing::debug!(event = "mesh.pull_failed", peer = %pulling.1.fmt_short(), %error);
            }
        });
    }

    /// Takes the records `peer` holds that this Node lacks, a page at a time, until `peer`
    /// delivers more new devices than its limit lets in.
    async fn pull(&self, peer: EndpointId) -> Result<()> {
        let mut have: Vec<(String, u64)> = self
            .table
            .lock()
            .expect("mesh table")
            .entries()
            .map(|entry| (entry.record.device_id.clone(), entry.record.seq))
            .collect();
        for _ in 0..=table::CAPACITY / PAGE_RECORDS {
            let reply = exchange(
                &self.endpoint,
                peer,
                &self.exchange_alpn,
                &Request::Digest {
                    have: Have::new(&have),
                },
            )
            .await?;
            let records: Vec<SignedMeshRecord> = serde_json::from_value(reply["records"].clone())?;
            ensure!(records.len() <= PAGE_RECORDS, "mesh page is too long");
            have.extend(records.iter().filter_map(|signed| {
                let record = MeshRecord::parse(&signed.payload).ok()?;
                Some((record.device_id, record.seq))
            }));
            let (_, limited) = self.accept_records(records, Delivery::Pulled(peer));
            if limited || reply["more"] != true {
                break;
            }
        }
        Ok(())
    }

    async fn broadcast(&self, signed: &SignedMeshRecord) {
        let Some(sender) = self.sender.get() else {
            return;
        };
        let message = match serde_json::to_vec(signed) {
            Ok(message) => message,
            Err(_) => return,
        };
        if let Err(error) = sender.broadcast(message.into()).await {
            tracing::debug!(event = "mesh.broadcast_failed", %error);
        }
    }

    /// Announces at start, on a change at most every 30 s, and every 10 minutes.
    async fn announcer(self: Arc<Self>) {
        let mut last: Option<tokio::time::Instant> = None;
        loop {
            let mut urgent = false;
            if let Some(at) = last {
                tokio::select! {
                    _ = self.wake.notified() => {}
                    _ = tokio::time::sleep_until(at + ANNOUNCE_EVERY) => {}
                }
                urgent = self.take_urgent();
                if !urgent {
                    tokio::time::sleep_until(at + ANNOUNCE_GAP).await;
                }
            }
            let due = urgent || last.is_none_or(|at| at.elapsed() >= ANNOUNCE_EVERY);
            match self.announce(due).await {
                Ok(true) => last = Some(tokio::time::Instant::now()),
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(event = "mesh.announce_failed", %error);
                    last = Some(tokio::time::Instant::now());
                }
            }
        }
    }

    /// Whether an urgent announcement was asked for, and peers would take it now: they keep a
    /// device's records 30 s apart by date, so one dated ahead of the clock waits.
    fn take_urgent(&self) -> bool {
        if !self
            .urgent
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            return false;
        }
        let held = self
            .table
            .lock()
            .expect("mesh table")
            .get(&self.device_id)
            .map(|entry| entry.record.seq);
        held.is_none_or(|seq| seq <= now_ms())
    }

    /// Signs, stores and broadcasts this Node's record when it changed or `due`.
    async fn announce(&self, due: bool) -> Result<bool> {
        let now = now_ms();
        let mut record = self.own_record(now);
        let held = self
            .table
            .lock()
            .expect("mesh table")
            .get(&self.device_id)
            .map(|entry| entry.record.clone());
        if let Some(held) = held {
            if !due
                && (MeshRecord {
                    seq: held.seq,
                    ..record.clone()
                }) == held
            {
                return Ok(false);
            }
            // Peers take a device's records 30 s apart by their dates.
            record.seq = record.seq.max(held.seq + table::MIN_INTERVAL_MS);
        }
        // Local addresses, listed last, give way until the record fits.
        while serde_json::to_string(&record)?.len() > record::MAX_PAYLOAD
            && record.addrs.pop().is_some()
        {}
        let signed = SignedMeshRecord::sign(&record, |payload| self.sign(payload))?;
        {
            let mut table = self.table.lock().expect("mesh table");
            let writes = table.insert_own(signed.clone(), record, now);
            self.queue(writes);
        }
        self.changes.send_modify(|generation| *generation += 1);
        self.broadcast(&signed).await;
        Ok(true)
    }

    fn sign(&self, payload: &[u8]) -> Result<String> {
        let secret = zeroize::Zeroizing::new(hex::encode(self.endpoint.secret_key().to_bytes()));
        Ok(vibeface_secure::Identity::from_secret_hex(&secret)?.sign(record::DOMAIN, payload)?)
    }

    /// Advertised addresses first, then public and local ones. Reachable from anywhere when a
    /// public address keeps a port this endpoint is bound to: the host has it, or its NAT or
    /// container maps one to one.
    fn own_record(&self, now: u64) -> MeshRecord {
        let addr = self.endpoint.addr();
        let ports: Vec<u16> = self
            .endpoint
            .bound_sockets()
            .iter()
            .map(SocketAddr::port)
            .collect();
        let public = |address: &&SocketAddr| crate::fetch::public(address.ip());
        let mut addrs: Vec<SocketAddr> = addr.ip_addrs().copied().collect();
        addrs.sort_by_key(|address| !crate::fetch::public(address.ip()));
        let mut addrs = super::advertised_first(&self.advertise, addrs);
        addrs.truncate(8);
        let reachable = if addrs
            .iter()
            .filter(public)
            .any(|address| ports.contains(&address.port()))
        {
            Reachable::Public
        } else if addrs.iter().any(|address| public(&address)) {
            Reachable::Nat
        } else {
            Reachable::Unknown
        };
        MeshRecord {
            v: 1,
            network: self.network.clone(),
            device_id: self.device_id.clone(),
            seq: now,
            ttl_s: record::DEFAULT_TTL_S,
            addrs,
            relay_url: addr.relay_urls().next().map(ToString::to_string),
            reachable,
            roles: self.roles.lock().expect("mesh roles").clone(),
        }
    }

    /// Joins again through the remembered and bootstrap Nodes while this Node has no neighbor,
    /// backing off from 30 s to 5 minutes. With fewer than 3 neighbors, it joins the bootstrap
    /// nodes that are not among them every 5 minutes, so one that restarted is a neighbor again.
    async fn rejoin(self: Arc<Self>) {
        let mut wait = JOIN_RETRY;
        let mut bootstrap_at = Instant::now();
        loop {
            let regained = tokio::select! {
                _ = tokio::time::sleep(wait) => false,
                _ = self.regain.notified() => true,
                _ = self.refresh_bootstrap.notified() => {
                    let peers = self.bootstrap_peers().await;
                    if self.neighbors.lock().expect("mesh neighbors").is_empty() {
                        self.join(self.candidates(peers)).await;
                    }
                    continue;
                }
            };
            let neighbors = self.neighbors.lock().expect("mesh neighbors").clone();
            if regained {
                let peers = self.candidates(self.bootstrap_peers().await);
                tracing::debug!(event = "mesh.rejoin_network_changed", peers = peers.len());
                self.join(peers).await;
                wait = JOIN_RETRY;
                bootstrap_at = Instant::now();
            } else if neighbors.is_empty() {
                let peers = self.candidates(self.bootstrap_peers().await);
                tracing::debug!(event = "mesh.rejoin", peers = peers.len());
                self.join(peers).await;
                wait = (wait * 2).min(JOIN_RETRY_MAX);
                bootstrap_at = Instant::now();
            } else {
                wait = JOIN_RETRY;
                if neighbors.len() < FEW_NEIGHBORS && bootstrap_at.elapsed() >= JOIN_RETRY_MAX {
                    bootstrap_at = Instant::now();
                    let peers = absent(self.bootstrap_peers().await, &neighbors);
                    tracing::debug!(event = "mesh.rejoin_bootstrap", peers = peers.len());
                    self.join(peers).await;
                }
            }
        }
    }

    /// Asks up to three neighbors for `device`'s record, within 8 s altogether.
    async fn ask_neighbors(&self, device: &str) -> Option<MeshRecord> {
        let neighbors: Vec<EndpointId> = self
            .neighbors
            .lock()
            .expect("mesh neighbors")
            .iter()
            .filter(|peer| device_id(peer) != device)
            .take(LOOKUP_NEIGHBORS)
            .copied()
            .collect();
        let request = Request::Lookup {
            device_id: device.to_owned(),
        };
        let mut asks: FuturesUnordered<_> = neighbors
            .into_iter()
            .map(|peer| exchange(&self.endpoint, peer, &self.exchange_alpn, &request))
            .collect();
        let signed = tokio::time::timeout(LOOKUP_BUDGET, async {
            while let Some(reply) = asks.next().await {
                if let Some(signed) = reply
                    .ok()
                    .and_then(|reply| found(&reply, &self.network, device))
                {
                    return Some(signed);
                }
            }
            None
        })
        .await
        .ok()
        .flatten()?;
        let record = MeshRecord::parse(&signed.payload).ok();
        self.accept_records(vec![signed], Delivery::Asked);
        record
    }

    async fn serve(self: Arc<Self>, connection: Connection) {
        let remote = connection.remote_id();
        let peer = self.answering_peers.for_peer(remote);
        let limit = (self.answering.clone(), peer.slots.clone(), EXCHANGE_TIMEOUT);
        let mesh = Arc::downgrade(&self);
        drop(self);
        serve_streams_within(
            connection,
            Some(limit),
            MAX_REQUEST,
            move |request: Request| {
                let mesh = mesh.clone();
                async move {
                    mesh.upgrade()
                        .context("the mesh stopped")?
                        .answer(remote, request)
                        .await
                }
            },
        )
        .await;
    }

    /// Answers one exchange request from `remote`.
    pub async fn answer(&self, remote: EndpointId, request: Request) -> Result<Value> {
        match request {
            Request::Digest { have } => {
                self.admit(remote, true)?;
                let (records, more) = self.page(&have)?;
                // Only pages that carry records cost this Node bandwidth.
                ensure!(
                    records.is_empty() || self.pages.lock().expect("mesh pages").take(),
                    "this Node is answering too many mesh digests; ask again later"
                );
                if let Some(limit) = self.limits.lock().expect("mesh limits").get_mut(&remote) {
                    limit.more = more;
                }
                Ok(json!({"records":records,"more":more}))
            }
            Request::Lookup { device_id } => {
                self.admit(remote, false)?;
                let now = now_ms();
                let record = self
                    .table
                    .lock()
                    .expect("mesh table")
                    .get(&device_id)
                    .filter(|entry| entry.online(now))
                    .map(|entry| entry.signed.clone());
                Ok(json!({"record":record}))
            }
            Request::ProbeRelay { url } => {
                {
                    let mut limits = self.limits.lock().expect("mesh limits");
                    let limit = limits.entry(remote).or_default();
                    ensure!(
                        limit.probe_at.is_none_or(|at| at.elapsed() >= PROBE_EVERY),
                        "a device asks for a relay probe at most once a minute"
                    );
                    limit.probe_at = Some(Instant::now());
                }
                // The asker learns only that the check failed, not what this Node saw.
                let (latency, _) = super::relay::check_relay(&url, self.allow_private)
                    .await
                    .map_err(|error| {
                        tracing::debug!(event = "mesh.probe_failed", %url, error = %format!("{error:#}"));
                        anyhow::anyhow!("the relay check failed")
                    })?;
                Ok(json!({"ok":true,"latency_ms":latency.as_millis() as u64}))
            }
        }
    }

    fn admit(&self, remote: EndpointId, digest: bool) -> Result<()> {
        let mut limits = self.limits.lock().expect("mesh limits");
        let limit = limits.entry(remote).or_default();
        if digest {
            ensure!(
                limit.more
                    || limit
                        .digest_at
                        .is_none_or(|at| at.elapsed() >= DIGEST_EVERY),
                "a device asks for a mesh digest at most every 10 seconds"
            );
            limit.digest_at = Some(Instant::now());
            limit.more = false;
        } else {
            match &mut limit.lookups {
                (Some(start), count) if start.elapsed() < Duration::from_secs(1) => {
                    ensure!(
                        *count < LOOKUPS_PER_SECOND,
                        "a device makes at most 5 mesh lookups a second"
                    );
                    *count += 1;
                }
                lookups => *lookups = (Some(Instant::now()), 1),
            }
        }
        Ok(())
    }

    /// The records held here that `have` lacks, at most 2000 and about 4 MiB.
    fn page(&self, have: &Have) -> Result<(Vec<SignedMeshRecord>, bool)> {
        let bits = have.open()?;
        let now = now_ms();
        let table = self.table.lock().expect("mesh table");
        let mut records = Vec::new();
        let mut bytes = 0;
        for entry in table.online(now) {
            if have.contains(&bits, &entry.record.device_id, entry.record.seq) {
                continue;
            }
            // Escaped inside the reply, the payload can take twice its length.
            let size = 2 * entry.signed.payload.len() + entry.signed.signature.len() + 32;
            if records.len() == PAGE_RECORDS || bytes + size > PAGE_BYTES {
                return Ok((records, true));
            }
            bytes += size;
            records.push(entry.signed.clone());
        }
        Ok((records, false))
    }
}

fn gateway_ttl(ok: bool) -> Duration {
    if ok {
        GATEWAY_OK_FOR
    } else {
        GATEWAY_FAILED_FOR
    }
}

/// Keep cross-connection limits through the longest rate window, even after a disconnect.
fn forget_idle(
    limits: &Mutex<HashMap<EndpointId, Limit>>,
    buckets: &Mutex<HashMap<EndpointId, Bucket>>,
    checks: &Mutex<GatewayChecks>,
    now: Instant,
) {
    fn prune<K: Eq + std::hash::Hash, T>(
        table: &Mutex<HashMap<K, T>>,
        active: impl Fn(&T) -> bool,
    ) {
        let mut table = table.lock().expect("mesh cleanup");
        table.retain(|_, entry| active(entry));
        if table.capacity() > 4 * table.len() {
            table.shrink_to_fit();
        }
    }
    let recent = |at| now.saturating_duration_since(at) < Duration::from_secs(60);
    prune(limits, |limit| {
        [limit.digest_at, limit.lookups.0, limit.probe_at]
            .into_iter()
            .flatten()
            .any(recent)
    });
    prune(buckets, |bucket| recent(bucket.at));
    prune(checks, |(ok, at)| {
        now.saturating_duration_since(*at) < gateway_ttl(*ok)
    });
}

/// Looks `device` up through `net`, which runs no mesh of its own, as a stopped Node's join
/// does: in `db`'s records, then asking the Nodes they name and the bootstrap nodes, within 8 s.
pub async fn find_through(
    net: &Net,
    config: &MeshConfig,
    db: &Path,
    device: &str,
) -> Option<MeshRecord> {
    let own = device_id(&net.endpoint.id());
    let now = now_ms();
    let mut candidates = Vec::new();
    match Table::open(db, &own, &config.network, now) {
        Ok((table, _)) => {
            if let Some(entry) = table.get(device).filter(|entry| entry.online(now)) {
                return Some(entry.record.clone());
            }
            candidates.extend(
                recent(&table, &own, config.allow_private)
                    .into_iter()
                    .filter_map(|entry| record_addr(&entry.record, config.allow_private).ok()),
            );
        }
        Err(error) => tracing::debug!(event = "mesh.table_unavailable", %error),
    }
    for value in &config.bootstrap {
        if let Ok(link) = bootstrap_link(value)
            && let Ok(addr) = super::link_addr(&link).await
        {
            candidates.push(addr);
        }
    }
    let alpn = exchange_alpn(&config.network);
    let request = Request::Lookup {
        device_id: device.to_owned(),
    };
    let mut asks: FuturesUnordered<_> = candidates
        .into_iter()
        .filter(|addr| addr.id != net.endpoint.id())
        .map(|addr| exchange(&net.endpoint, addr, &alpn, &request))
        .collect();
    let signed = tokio::time::timeout(LOOKUP_BUDGET, async {
        while let Some(reply) = asks.next().await {
            if let Some(signed) = reply
                .ok()
                .and_then(|reply| found(&reply, &config.network, device))
            {
                return Some(signed);
            }
        }
        None
    })
    .await
    .ok()
    .flatten()?;
    MeshRecord::parse(&signed.payload).ok()
}

/// `url` answers `/api/info` as `device`, over HTTPS to an address checked to be public unless
/// `allow_private`.
async fn verify_gateway(url: &str, device: &str, allow_private: bool) -> Result<()> {
    let url = super::http_origin(url)?;
    ensure!(url.scheme() == "https", "a gateway is an HTTPS origin");
    let host = url.host_str().context("the gateway has no host")?;
    let port = url
        .port_or_known_default()
        .context("the gateway has no port")?;
    let addresses: Vec<SocketAddr> = tokio::time::timeout(
        GATEWAY_TIMEOUT,
        tokio::net::lookup_host((host.trim_matches(['[', ']']), port)),
    )
    .await
    .context("the gateway did not resolve in time")??
    .collect();
    let address = *addresses.first().context("the gateway does not resolve")?;
    ensure!(
        allow_private
            || addresses
                .iter()
                .all(|address| crate::fetch::public(address.ip())),
        "the gateway is on a private network"
    );
    let mut client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(GATEWAY_TIMEOUT)
        .timeout(GATEWAY_TIMEOUT);
    if let Some(domain) = url.domain() {
        // Connect to the address checked above, not to a second lookup's answer.
        client = client.resolve(domain, address);
    }
    let mut response = client
        .build()?
        .get(url.join("/api/info")?)
        .send()
        .await?
        .error_for_status()?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            body.len() + chunk.len() <= GATEWAY_INFO_BYTES,
            "the gateway's /api/info is too large"
        );
        body.extend_from_slice(&chunk);
    }
    let info: Value = serde_json::from_slice(&body)?;
    ensure!(
        info["device_id"] == device,
        "the gateway answers for another device"
    );
    Ok(())
}

#[derive(Debug, Clone)]
struct Exchange(Weak<Mesh>);

impl ProtocolHandler for Exchange {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        if let Some(mesh) = self.0.upgrade() {
            mesh.serve(connection).await;
        }
        Ok(())
    }
}

/// Finds devices for this endpoint's dials in the mesh records: an expired record still names
/// where its device was, and a neighbor may know where it is now.
#[derive(Debug)]
struct Lookup(Weak<Mesh>);

impl AddressLookup for Lookup {
    fn publish(&self, _data: &EndpointData) {
        if let Some(mesh) = self.0.upgrade() {
            mesh.wake.notify_one();
        }
    }

    fn resolve(
        &self,
        id: EndpointId,
    ) -> Option<BoxStream<'static, Result<Item, address_lookup::Error>>> {
        let mesh = self.0.upgrade()?;
        let device = device_id(&id);
        if device == mesh.device_id {
            return None;
        }
        let held = mesh.table.lock().expect("mesh table").get(&device).cloned();
        let allow_private = mesh.allow_private;
        let item = move |record: &MeshRecord, seen_ms: u64| {
            let addr = record_addr(record, allow_private).ok()?;
            Some(Ok(Item::new(
                EndpointInfo::from_parts(id, EndpointData::new(addr.addrs.into_iter().collect())),
                "mesh",
                Some(seen_ms * 1000),
            )))
        };
        let now = now_ms();
        let held_item = held
            .as_ref()
            .and_then(|entry| item(&entry.record, entry.last_seen_ms));
        if held.as_ref().is_some_and(|entry| entry.online(now)) {
            return Some(futures_util::stream::iter(held_item).boxed());
        }
        let fresh = futures_util::stream::once(async move {
            let record = mesh.ask_neighbors(&device).await?;
            item(&record, now_ms())
        })
        .filter_map(std::future::ready);
        Some(futures_util::stream::iter(held_item).chain(fresh).boxed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bootstrap_nodes_are_node_links_that_say_where_to_reach_them() {
        let id = "eb963306d731fa49648858f7a5489bd45aa1b96be18adb30e9909b9f8dd4b2dc";
        let full = bootstrap_link(&format!(
            "vibeface://node/{id}?addr=127.0.0.1:4792&relay=http://node.example:3340"
        ))
        .unwrap();
        assert_eq!(full.device_id(), id);
        let addr = super::super::link_addr(&full).await.unwrap();
        assert_eq!(device_id(&addr.id), id);
        assert_eq!(
            addr.ip_addrs().copied().collect::<Vec<_>>(),
            ["127.0.0.1:4792".parse::<SocketAddr>().unwrap()]
        );
        assert_eq!(
            addr.relay_urls().next().unwrap().to_string(),
            "http://node.example:3340/"
        );
        let relay_only =
            bootstrap_link(&format!("vibeface://node/{id}?relay=https://relay.example")).unwrap();
        assert!(relay_only.addrs.is_empty());
        for bad in [
            format!("vibeface://node/{id}"),
            format!("vibeface://{id}@node.example:4792"),
            format!("https://node/{id}?addr=node.example:4792"),
            format!("vibeface://node/{id}?addr=node.example:4792&relay=http://user@x"),
            format!("vibeface://node/{id}?addr=node.example:4792&other=1"),
            "vibeface://node/zz?addr=node.example:4792".into(),
        ] {
            assert!(bootstrap_link(&bad).is_err(), "{bad}");
        }
        let public = MeshConfig::public().unwrap();
        assert!(public.enabled && public.network == DEFAULT_NETWORK);
        assert_eq!(
            bootstrap_link(&public.bootstrap[0]).unwrap().device_id(),
            default_bootstrap_id().unwrap()
        );
        assert!(
            MeshConfig {
                network: "Bad".into(),
                ..MeshConfig::default()
            }
            .validate()
            .is_err()
        );
        let twice = MeshConfig {
            bootstrap: vec![public.bootstrap[0].clone(); 2],
            ..MeshConfig::default()
        };
        assert!(twice.validate().is_err());
        let advertise = |addrs: &[&str]| MeshConfig {
            advertise: addrs.iter().map(|addr| addr.parse().unwrap()).collect(),
            ..MeshConfig::default()
        };
        assert!(
            advertise(&["203.0.113.7:4792", "[2001:db8::1]:4792"])
                .validate()
                .is_ok()
        );
        for bad in [
            &["203.0.113.7:4792", "203.0.113.7:4792"][..],
            &["0.0.0.0:4792"],
            &["203.0.113.7:0"],
            &["203.0.113.7:1"; 9],
        ] {
            assert!(advertise(bad).validate().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn rejoining_takes_the_bootstrap_nodes_that_are_not_neighbors() {
        let ids: Vec<EndpointId> = (1..=3u8)
            .map(|n| iroh::SecretKey::from_bytes(&[n; 32]).public())
            .collect();
        let neighbors = HashSet::from([ids[1]]);
        assert_eq!(absent(ids.clone(), &neighbors), [ids[0], ids[2]]);
        assert!(absent(ids.clone(), &ids.iter().copied().collect()).is_empty());
    }

    #[test]
    fn rejoining_prefers_online_records_but_keeps_expired_fallback() {
        let now = 10_000_000;
        let online = entry("a".repeat(64), now - 1_000);
        let expired = entry("b".repeat(64), now - 1_800_001);
        let preferred = prioritize_online(vec![&online, &expired], now);
        assert_eq!(preferred.len(), 2);
        assert_eq!(preferred[0].record.device_id, online.record.device_id);
        assert_eq!(prioritize_online(vec![&expired], now).len(), 1);
    }

    #[test]
    fn rejoining_prioritizes_online_records_before_candidate_cap() {
        let now = 10_000_000;
        let mut entries: Vec<_> = (0..CANDIDATES)
            .map(|index| entry(format!("{index:064x}"), now - 1_800_001))
            .collect();
        let online = entry("f".repeat(64), now - 1_000);
        entries.push(online);
        let selected = prioritize_online(entries.iter().collect(), now);
        assert_eq!(selected.len(), CANDIDATES);
        assert!(
            selected
                .iter()
                .any(|entry| entry.record.device_id == "f".repeat(64))
        );
    }

    fn entry(device_id: String, seq: u64) -> table::Entry {
        table::Entry {
            signed: SignedMeshRecord {
                payload: String::new(),
                signature: String::new(),
            },
            record: MeshRecord {
                v: 1,
                network: "vibeface".into(),
                device_id,
                seq,
                ttl_s: record::DEFAULT_TTL_S,
                addrs: vec![],
                relay_url: None,
                reachable: Reachable::Public,
                roles: vec![],
            },
            first_seen_ms: seq,
            last_seen_ms: seq,
        }
    }

    struct Node {
        net: Arc<Net>,
        mesh: Arc<Mesh>,
        router: iroh::protocol::Router,
    }

    impl Node {
        async fn start(secret: &str, db: &Path, bootstrap: Vec<String>) -> Result<Self> {
            let config = crate::net::NetworkConfig {
                bind: Some("127.0.0.1:0".parse()?),
                ..Default::default()
            };
            let net = Arc::new(Net::bind(secret, &config, 0, vec![]).await?);
            let mesh = MeshConfig {
                enabled: true,
                network: "loopback".into(),
                bootstrap,
                allow_private: true,
                advertise: vec![],
            };
            net.start_mesh(&mesh, db).await?;
            let mesh = net.mesh().context("the mesh did not start")?;
            let router = mesh
                .accept(iroh::protocol::Router::builder(net.endpoint.clone()))
                .spawn();
            Ok(Self { net, mesh, router })
        }

        fn bootstrap(&self) -> String {
            let port = self.net.endpoint.bound_sockets()[0].port();
            format!(
                "vibeface://node/{}?addr=127.0.0.1:{port}",
                self.mesh.device_id
            )
        }

        /// Waits until this Node holds `count` records that name an address.
        async fn holds(&self, count: usize) -> Result<()> {
            let held = || {
                self.mesh
                    .records()
                    .iter()
                    .filter(|entry| !entry.record.addrs.is_empty())
                    .count()
            };
            tokio::time::timeout(Duration::from_secs(20), async {
                while held() < count {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .with_context(|| format!("a Node holds {} records, not {count}", held()))
        }

        async fn stop(self) {
            let _ = self.router.shutdown().await;
            self.net.close().await;
        }
    }

    #[test]
    fn mesh_cleanup_keeps_each_active_window_and_releases_idle_capacity() {
        let id = |n| iroh::SecretKey::from_bytes(&[n; 32]).public();
        let mut buckets = HashMap::with_capacity(4096);
        buckets.insert(id(1), Bucket::new());
        let start = Instant::now();
        let later = start + Duration::from_secs(60);
        let mut limits = HashMap::with_capacity(4096);
        for n in 1..=4 {
            let mut limit = Limit {
                digest_at: Some(start),
                ..Default::default()
            };
            match n {
                2 => limit.digest_at = Some(later),
                3 => limit.lookups = (Some(later), LOOKUPS_PER_SECOND),
                4 => limit.probe_at = Some(later),
                _ => {}
            }
            limits.insert(id(n), limit);
        }
        buckets.insert(
            id(2),
            Bucket {
                at: later,
                ..Bucket::new()
            },
        );
        let (limits, buckets) = (Mutex::new(limits), Mutex::new(buckets));
        let checks = Mutex::new(HashMap::from([
            (("a".into(), "url".into()), (true, start)),
            (("b".into(), "url".into()), (false, start)),
        ]));
        forget_idle(&limits, &buckets, &checks, later);
        assert_eq!(limits.lock().unwrap().len(), 3);
        assert!(!limits.lock().unwrap().contains_key(&id(1)));
        assert_eq!(buckets.lock().unwrap().len(), 1);
        assert!(buckets.lock().unwrap().contains_key(&id(2)));
        assert_eq!(checks.lock().unwrap().len(), 2);
        forget_idle(&limits, &buckets, &checks, later + Duration::from_secs(60));
        assert_eq!(limits.lock().unwrap().capacity(), 0);
        assert_eq!(buckets.lock().unwrap().capacity(), 0);
        forget_idle(&limits, &buckets, &checks, start + GATEWAY_FAILED_FOR);
        assert_eq!(
            checks.lock().unwrap().values().copied().collect::<Vec<_>>(),
            [(true, start)]
        );
        forget_idle(&limits, &buckets, &checks, start + GATEWAY_OK_FOR);
        assert_eq!(checks.lock().unwrap().capacity(), 0);
    }

    #[tokio::test]
    async fn only_one_mesh_start_opens_a_store_after_a_failed_attempt() -> Result<()> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("mesh-start-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let config = crate::net::NetworkConfig {
            bind: Some("127.0.0.1:0".parse()?),
            ..Default::default()
        };
        let secret = crate::crypto::LocalIdentity::generate()
            .secret_key_hex
            .clone();
        let net = Net::bind(&secret, &config, 0, vec![]).await?;
        let mesh = MeshConfig {
            enabled: true,
            network: "loopback".into(),
            ..Default::default()
        };
        let (a, b) = (dir.join("a.sqlite3"), dir.join("b.sqlite3"));
        assert!(net.start_mesh(&mesh, &dir).await.is_err());
        let (first, second) = tokio::join!(net.start_mesh(&mesh, &a), net.start_mesh(&mesh, &b));
        assert_ne!(first.is_ok(), second.is_ok());
        assert_eq!((a.exists(), b.exists()), (first.is_ok(), second.is_ok()));
        assert!(net.mesh().is_some());
        net.close().await;
        drop(net);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn gateway_lookup_requires_a_current_record_and_matching_check() -> Result<()> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("mesh-gateway-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let secret = crate::crypto::LocalIdentity::generate();
        let node = Node::start(&secret.secret_key_hex, &dir.join("mesh.sqlite3"), vec![]).await?;
        let url = "https://gateway.example".to_string();
        for (device, seq, ok) in [
            ("live", now_ms(), true),
            ("old", 0, true),
            ("failed", now_ms(), false),
        ] {
            let mut e = entry(device.to_owned(), seq);
            e.record.roles.push(Role::Gateway { url: url.clone() });
            node.mesh.table().insert_own(e.signed, e.record, seq);
            node.mesh
                .gateway_checks
                .lock()
                .unwrap()
                .insert((device.to_owned(), url.clone()), (ok, Instant::now()));
        }
        let live = node.mesh.gateway_of("live").await;
        let old = node.mesh.gateway_of("old").await;
        let failed = node.mesh.gateway_of("failed").await;
        let missing = node.mesh.gateway_of("missing").await;
        node.stop().await;
        std::fs::remove_dir_all(dir)?;
        assert_eq!(live, Some(url));
        assert_eq!((old, failed, missing), (None, None, None));
        Ok(())
    }

    #[test]
    fn bootstrap_refresh_replaces_dns_answers_and_rejects_late_results() {
        let peer = iroh::SecretKey::from_bytes(&[7; 32]).public();
        let link = format!(
            "vibeface://node/{}?addr=node.example:4100",
            device_id(&peer)
        );
        let mut bootstrap = Bootstrap::default();
        let lookup = AddressBook::default();
        let ip = |last| SocketAddr::from(([192, 0, 2, last], 4100));
        let own = iroh::SecretKey::from_bytes(&[8; 32]).public();
        bootstrap.configure(std::slice::from_ref(&link), &lookup);
        let mut snapshot = bootstrap.clone();
        snapshot.nodes[0].dns.insert(0, vec![ip(1)]);
        let hints = snapshot.hints(own);
        bootstrap.publish(snapshot, &lookup, hints);
        bootstrap.configure(&[link], &lookup);
        assert_eq!(bootstrap.nodes[0].dns[&0], [ip(1)]);
        let mut next = bootstrap.clone();
        next.nodes[0].dns.insert(0, vec![ip(2)]);
        let hints = next.hints(own);
        bootstrap.publish(next, &lookup, hints);
        let info = lookup.get_endpoint_info(peer).unwrap();
        assert_eq!(
            info.addrs().collect::<Vec<_>>(),
            [&TransportAddr::Ip(ip(2))]
        );
        let stale = bootstrap.clone();
        let hints = stale.hints(own);
        bootstrap.configure(&[], &lookup);
        assert!(bootstrap.publish(stale, &lookup, hints).is_empty());
        assert!(lookup.get_endpoint_info(peer).is_none());
    }

    #[test]
    fn bootstrap_removal_never_restores_superseded_or_forgotten_members() {
        let peer = iroh::SecretKey::from_bytes(&[7; 32]).public();
        let addr =
            |port| EndpointAddr::new(peer).with_ip_addr(SocketAddr::from(([127, 0, 0, 1], port)));
        let lookup = AddressBook::default();
        lookup.learn(addr(4100));
        lookup.publish_bootstrap(vec![addr(4100)]);
        lookup.retain_bootstrap(|_| false);
        assert_eq!(lookup.get_endpoint_info(peer).unwrap().addrs().count(), 1);
        lookup.publish_bootstrap(vec![addr(4101)]);
        lookup.learn(addr(4102));
        lookup.retain_bootstrap(|_| false);
        let current = lookup.get_endpoint_info(peer).unwrap();
        assert!(current.addrs().eq(addr(4102).addrs.iter()));
        lookup.publish_bootstrap(vec![addr(4103)]);
        lookup.forget(peer);
        lookup.retain_bootstrap(|_| false);
        assert!(lookup.get_endpoint_info(peer).is_none());
    }

    #[tokio::test]
    async fn replacing_bootstrap_drops_obsolete_routes_but_keeps_member_addresses() -> Result<()> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("mesh-routes-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let secret = crate::crypto::LocalIdentity::generate();
        let node = Node::start(&secret.secret_key_hex, &dir.join("mesh.sqlite3"), vec![]).await?;
        let peer = iroh::SecretKey::from_bytes(&[7; 32]).public();
        let address = |port| SocketAddr::from(([127, 0, 0, 1], port));
        let link = |port| {
            format!(
                "vibeface://node/{}?addr={}",
                device_id(&peer),
                address(port)
            )
        };
        let member = EndpointAddr::new(peer).with_ip_addr(address(4100));
        node.net.learn(&member).await;
        let routes = || {
            node.net
                .lookup
                .get_endpoint_info(peer)
                .into_iter()
                .flat_map(|info| info.addrs().cloned().collect::<Vec<_>>())
                .collect::<HashSet<_>>()
        };
        node.mesh.set_bootstrap(vec![link(4101)]).await;
        node.mesh.neighbors.lock().unwrap().insert(peer);
        node.mesh.set_bootstrap(vec![link(4102)]).await;
        let replaced = routes();
        let dns = format!("vibeface://node/{}?addr=localhost:4103", device_id(&peer));
        node.mesh.set_bootstrap(vec![dns]).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while !routes()
                .iter()
                .any(|a| matches!(a, TransportAddr::Ip(ip) if ip.port() == 4103))
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        node.mesh.set_bootstrap(vec![]).await;
        let removed = routes();
        node.stop().await;
        std::fs::remove_dir_all(dir)?;
        assert_eq!(
            replaced,
            HashSet::from([
                TransportAddr::Ip(address(4100)),
                TransportAddr::Ip(address(4102))
            ])
        );
        assert_eq!(removed, HashSet::from([TransportAddr::Ip(address(4100))]));
        Ok(())
    }

    #[tokio::test]
    async fn closing_mesh_cancels_a_stalled_pull() -> Result<()> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("mesh-pull-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let secret = crate::crypto::LocalIdentity::generate();
        let node = Node::start(&secret.secret_key_hex, &dir.join("mesh.sqlite3"), vec![]).await?;
        let peer = Endpoint::builder(iroh::endpoint::presets::Minimal)
            .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0".parse::<SocketAddr>()?)?
            .alpns(vec![node.mesh.exchange_alpn.clone()])
            .bind()
            .await?;
        node.net.learn(&peer.addr()).await;
        let result = tokio::time::timeout(Duration::from_secs(5), async {
            node.mesh.spawn_pull(peer.id()).await;
            let connection = peer.accept().await.context("peer stopped")?.await?;
            let _stream = connection.accept_bi().await?;
            let other = iroh::SecretKey::from_bytes(&[7; 32]).public();
            node.mesh.spawn_pull(other).await;
            ensure!(node.mesh.pulling.lock().unwrap().len() == 2);
            node.mesh.close().await;
            node.mesh.spawn_pull(other).await;
            ensure!(
                node.mesh.pulling.lock().unwrap().is_empty(),
                "a stalled pull outlived Mesh::close"
            );
            Ok::<_, anyhow::Error>(())
        })
        .await;
        peer.close().await;
        node.stop().await;
        std::fs::remove_dir_all(dir)?;
        result?
    }

    #[tokio::test]
    async fn cancelled_exchanges_release_the_last_peer_quota() -> Result<()> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("mesh-quota-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let secret = || {
            crate::crypto::LocalIdentity::generate()
                .secret_key_hex
                .clone()
        };
        let a = Node::start(&secret(), &dir.join("a.sqlite3"), vec![]).await?;
        let b = Node::start(&secret(), &dir.join("b.sqlite3"), vec![]).await?;
        let result = async {
            let connect = || a.net.endpoint.connect(b.net.addr(), &b.mesh.exchange_alpn);
            let mut first = Box::pin(a.mesh.clone().serve(connect().await?));
            let mut second = Box::pin(a.mesh.clone().serve(connect().await?));
            let peers = || a.mesh.answering_peers.0.lock().unwrap().len();
            ensure!(futures_util::poll!(&mut first).is_pending());
            ensure!(futures_util::poll!(&mut second).is_pending());
            ensure!(peers() == 1);
            drop(first);
            ensure!(peers() == 1, "the other connection still holds the quota");
            drop(second);
            ensure!(peers() == 0, "cancelled exchange retained the peer quota");
            Ok::<_, anyhow::Error>(())
        }
        .await;
        b.stop().await;
        a.stop().await;
        std::fs::remove_dir_all(dir)?;
        result
    }

    fn signed_record(identity: &vibeface_secure::Identity) -> SignedMeshRecord {
        let record = MeshRecord {
            v: 1,
            network: "loopback".into(),
            device_id: identity.device_id(),
            seq: now_ms(),
            ttl_s: record::DEFAULT_TTL_S,
            addrs: vec![],
            relay_url: None,
            reachable: Reachable::Unknown,
            roles: vec![],
        };
        SignedMeshRecord::sign(&record, |payload| {
            Ok(identity.sign(record::DOMAIN, payload)?)
        })
        .unwrap()
    }

    /// A neighbor delivers ten thousand records of new devices into a table that holds at
    /// most 100. It adds about 200 of them, no more than its limit lets through, and none of
    /// the 50 records known before is dropped. Strangers' records a member forwards are limited
    /// too; a member's own record and pages pulled from a member are not.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_flood_of_new_records_neither_passes_the_limit_nor_drops_known_ones() -> Result<()> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("mesh-flood-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let secret = crate::crypto::LocalIdentity::generate()
            .secret_key_hex
            .clone();
        let node = Node::start(&secret, &dir.join("mesh.sqlite3"), vec![]).await?;
        let result = async {
            node.mesh.table().set_capacity(100);
            let known: Vec<vibeface_secure::Identity> = (0..50)
                .map(|_| vibeface_secure::Identity::generate().unwrap())
                .collect();
            let (accepted, _) = node
                .mesh
                .accept_records(known.iter().map(signed_record).collect(), Delivery::Asked);
            assert_eq!(accepted.len(), 50);

            let flood: Vec<SignedMeshRecord> = (0..10_000)
                .map(|_| signed_record(&vibeface_secure::Identity::generate().unwrap()))
                .collect();
            let neighbor = endpoint_id(&crate::crypto::LocalIdentity::generate().device_id()?)?;
            let started = Instant::now();
            let mut added = 0;
            let mut limited = false;
            for signed in flood {
                let (accepted, dropped) = node
                    .mesh
                    .accept_records(vec![signed], Delivery::Gossip(neighbor));
                added += accepted.len();
                limited |= dropped;
            }
            let allowed =
                NEW_RECORDS_BURST + started.elapsed().as_secs_f64() * NEW_RECORDS_PER_SECOND + 1.0;
            assert!(limited && added as f64 <= allowed, "{added} > {allowed}");
            {
                let table = node.mesh.table();
                assert!(table.entries().count() <= 100);
                assert!(
                    known
                        .iter()
                        .all(|identity| table.get(&identity.device_id()).is_some()),
                    "a record known before the flood was dropped"
                );
            }

            let member = vibeface_secure::Identity::generate()?;
            node.mesh.join_peers(&[member.device_id()]).await;
            let member_id = endpoint_id(&member.device_id())?;
            let forwarded: Vec<SignedMeshRecord> = (0..300)
                .map(|_| signed_record(&vibeface_secure::Identity::generate().unwrap()))
                .collect();
            let (accepted, limited) = node
                .mesh
                .accept_records(forwarded, Delivery::Gossip(member_id));
            assert!(
                limited && accepted.len() < 300,
                "strangers' records a member forwards are limited"
            );
            let (accepted, _) = node
                .mesh
                .accept_records(vec![signed_record(&member)], Delivery::Gossip(neighbor));
            assert_eq!(accepted.len(), 1, "a member's own record is not limited");
            let pulled: Vec<SignedMeshRecord> = (0..300)
                .map(|_| signed_record(&vibeface_secure::Identity::generate().unwrap()))
                .collect();
            let (_, limited) = node
                .mesh
                .accept_records(pulled, Delivery::Pulled(member_id));
            assert!(!limited, "a page pulled from a member is not limited");
            Ok::<_, anyhow::Error>(())
        }
        .await;
        node.stop().await;
        let _ = std::fs::remove_dir_all(dir);
        result
    }

    /// After a network change a Node announces its unchanged record again at once, which its
    /// neighbor takes as a newer one.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_network_change_announces_again_at_once() -> Result<()> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("mesh-change-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let secret = || {
            crate::crypto::LocalIdentity::generate()
                .secret_key_hex
                .clone()
        };
        let a = Node::start(&secret(), &dir.join("a.sqlite3"), vec![]).await?;
        let b = Node::start(&secret(), &dir.join("b.sqlite3"), vec![a.bootstrap()]).await;
        let result = async {
            let b = b.as_ref().map_err(|error| anyhow::anyhow!("{error:#}"))?;
            a.holds(2).await?;
            let held_seq = || {
                a.mesh
                    .table()
                    .get(&b.mesh.device_id)
                    .map(|entry| entry.record.seq)
            };
            let before = held_seq().context("A holds B's record")?;
            b.net.network_changed(crate::net::ChangeSource::Wake).await;
            tokio::time::timeout(Duration::from_secs(5), async {
                while held_seq() <= Some(before) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .context("B announced again after the network change")?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Ok(b) = b {
            b.stop().await;
        }
        a.stop().await;
        let _ = std::fs::remove_dir_all(dir);
        result
    }

    /// A digest's filter of a full table fits in a request, and claims few records it lacks.
    #[test]
    fn a_full_tables_digest_filter_fits_in_a_request() {
        let held: Vec<(String, u64)> = (0..table::CAPACITY as u64)
            .map(|n| (format!("{n:064x}"), n))
            .collect();
        let have = Have::new(&held);
        let request = serde_json::to_vec(&Request::Digest { have: have.clone() }).unwrap();
        assert!(request.len() <= MAX_REQUEST, "{}", request.len());
        let bits = have.open().unwrap();
        assert!(
            held.iter()
                .all(|(device, seq)| have.contains(&bits, device, *seq))
        );
        let wrong = (0..10_000u64)
            .filter(|n| have.contains(&bits, &format!("{n:064x}"), n + 1))
            .count();
        assert!(wrong < 500, "{wrong} of 10000 claimed wrongly");
        let empty = Have::new(&[]);
        assert!(!empty.contains(&empty.open().unwrap(), &held[0].0, 0));
    }

    /// D joins through B alone and learns every Node; restarted with no bootstrap node, it joins
    /// again through the Nodes its table remembers.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_node_learns_the_mesh_through_one_bootstrap_node_and_rejoins_from_its_table()
    -> Result<()> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("mesh-loopback-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let secrets: Vec<String> = (0..4)
            .map(|_| {
                crate::crypto::LocalIdentity::generate()
                    .secret_key_hex
                    .clone()
            })
            .collect();
        let mut nodes = Vec::new();
        let result = async {
            let a = Node::start(&secrets[0], &dir.join("a.sqlite3"), vec![]).await?;
            let a_bootstrap = a.bootstrap();
            nodes.push(a);
            for (secret, db) in [(&secrets[1], "b.sqlite3"), (&secrets[2], "c.sqlite3")] {
                nodes.push(Node::start(secret, &dir.join(db), vec![a_bootstrap.clone()]).await?);
            }
            for node in &nodes {
                node.holds(3).await?;
            }
            let d = Node::start(
                &secrets[3],
                &dir.join("d.sqlite3"),
                vec![nodes[1].bootstrap()],
            )
            .await?;
            d.holds(4).await?;
            assert_eq!(d.mesh.counts().0, 4);

            let (a_id, c_id) = (
                nodes[0].mesh.device_id.clone(),
                nodes[2].mesh.device_id.clone(),
            );
            let reply = d
                .mesh
                .request(&a_id, &json!({"type":"lookup","device_id":c_id}))
                .await?;
            assert!(found(&reply, "loopback", &c_id).is_some());
            let unknown = d.mesh.request(&a_id, &json!({"type":"relay_grant"})).await;
            assert!(unknown.unwrap_err().to_string().contains("invalid request"));
            let large = json!({"type":"lookup","device_id":"a".repeat(MAX_REQUEST)});
            let large = d.mesh.request(&a_id, &large).await.unwrap_err();
            assert!(large.to_string().contains("frame too large"), "{large}");
            let stranger = endpoint_id(&crate::crypto::LocalIdentity::generate().device_id()?)?;
            let digest = |have: &[(String, u64)]| Request::Digest {
                have: Have::new(have),
            };
            let page = nodes[0].mesh.answer(stranger, digest(&[])).await?;
            assert!(
                page["records"]
                    .as_array()
                    .is_some_and(|records| records.len() >= 3)
            );
            assert!(
                nodes[0].mesh.answer(stranger, digest(&[])).await.is_err(),
                "one digest every 10 s"
            );
            // The filter leaves out the records the asker holds.
            let held: Vec<(String, u64)> = nodes[0]
                .mesh
                .records()
                .iter()
                .map(|entry| (entry.record.device_id.clone(), entry.record.seq))
                .collect();
            let other = endpoint_id(&crate::crypto::LocalIdentity::generate().device_id()?)?;
            let page = nodes[0].mesh.answer(other, digest(&held)).await?;
            assert_eq!(page["records"], json!([]));
            assert!(Have::new(&held).bits.len() < MAX_REQUEST);

            d.stop().await;
            let d = Node::start(&secrets[3], &dir.join("d.sqlite3"), vec![]).await?;
            assert!(d.mesh.records().len() >= 4, "the table outlives a restart");
            let rejoined = tokio::time::timeout(Duration::from_secs(20), async {
                while d.mesh.neighbors().is_empty() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await;
            nodes.push(d);
            rejoined.context("the restarted Node did not rejoin from its table")
        }
        .await;
        for node in nodes {
            node.stop().await;
        }
        let _ = std::fs::remove_dir_all(dir);
        result
    }
}
