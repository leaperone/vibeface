//! Node-to-Node transport (direct QUIC and outbound gateway attach):
//! - `SYNC`: strictly linear per-author Bot and ticket log (`hello`, `membership`, `pull`, `have`),
//!   address book exchange, and revocation reconciliation. Zero DAG, zero `forks`, zero `blobs`.
//! - `RPC`: mutually authenticated member RPCs for remote tickets, local log pulls, stateless
//!   `node_chat`, remote node/provider configuration & probes, and join approval.
use super::*;
use crate::clock::now_ms;
use crate::model::SignedEntry;
use crate::net::{self, AddressRecord, Net, SignedAddress, relay::RelayGrant};
use iroh::{
    endpoint::Connection,
    protocol::{AcceptError, ProtocolHandler, Router},
};
use std::sync::Weak;
use vibeface_protocol::tickets::NodeChatRequest;

const HELLO_INTERVAL: Duration = Duration::from_secs(60);
const PEER_TIMEOUT: Duration = Duration::from_secs(30);
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const MAX_ADDRESS_RECORDS: usize = 256;
const REMOVED_SYNC_BYTES: usize = 256 * 1024;
const REMOVED_SYNC_TIMEOUT: Duration = Duration::from_secs(10);
const JOIN_NOTICE_WAIT: Duration = Duration::from_secs(3);

#[derive(serde::Serialize, serde::Deserialize)]
struct AddressExchange {
    records: Vec<SignedAddress>,
}

impl AddressExchange {
    fn decode(input: &Value) -> Result<Self> {
        let parsed = <Self as serde::Deserialize>::deserialize(input)
            .map_err(|_| anyhow::anyhow!("invalid address exchange records"))?;
        ensure!(
            parsed.records.len() <= MAX_ADDRESS_RECORDS,
            "address exchange exceeds {MAX_ADDRESS_RECORDS} records"
        );
        Ok(parsed)
    }
}

#[derive(Clone, Default)]
pub(crate) struct PeerSync {
    pub(crate) boot: Option<String>,
    pub(crate) last_synced_at_ms: Option<i64>,
    pub(crate) syncing: bool,
    pub(crate) unreachable: bool,
    watched_link: Option<usize>,
}

pub(crate) struct RemovedSyncLimits {
    pub(crate) open: Arc<tokio::sync::Semaphore>,
    pub(crate) peers: net::PeerQuotas<1>,
}

impl Default for RemovedSyncLimits {
    fn default() -> Self {
        Self {
            open: Arc::new(tokio::sync::Semaphore::new(4)),
            peers: Default::default(),
        }
    }
}

pub(crate) struct McpForwardLimits {
    pub(crate) open: Arc<tokio::sync::Semaphore>,
    pub(crate) peers: net::PeerQuotas<4>,
}

impl Default for McpForwardLimits {
    fn default() -> Self {
        Self {
            open: Arc::new(tokio::sync::Semaphore::new(16)),
            peers: Default::default(),
        }
    }
}

fn membership_digest(state: &NetworkState) -> Result<String> {
    Ok(crate::crypto::digest(&serde_json::to_vec(state)?))
}

#[derive(Clone)]
struct Inbound {
    node: Weak<Runtime>,
    alpn: &'static [u8],
}

impl std::fmt::Debug for Inbound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Inbound({})", String::from_utf8_lossy(self.alpn))
    }
}

impl ProtocolHandler for Inbound {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let Some(node) = self.node.upgrade() else {
            return Ok(());
        };
        let peer = net::device_id(&connection.remote_id());
        node.accept_connection(self.alpn, connection)
            .await
            .map_err(|error| {
                let error = format!("{error:#}");
                tracing::warn!(
                    event = "net.accept_failed",
                    alpn = %String::from_utf8_lossy(self.alpn),
                    peer,
                    error,
                    "an incoming connection ended with an error"
                );
                AcceptError::from_err(std::io::Error::other(error))
            })
    }
}

/// The relay admits this device, the personal network's Nodes, joiners holding an open invite,
/// holders of the operator token or of a grant this Node signed and, when open, anyone, but
/// never a blocked device. Only connections from outside the personal network count toward
/// `relay_max_clients`.
pub(super) struct RelayAccess {
    node: Weak<Runtime>,
    counted: std::sync::Mutex<std::collections::HashSet<iroh_relay::server::ConnectionId>>,
}
impl RelayAccess {
    pub(super) fn new(node: Weak<Runtime>) -> Self {
        Self {
            node,
            counted: Default::default(),
        }
    }
}
impl std::fmt::Debug for RelayAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RelayAccess")
    }
}
impl iroh_relay::server::AccessControl for RelayAccess {
    async fn on_connect(
        &self,
        request: &iroh_relay::server::ClientRequest,
    ) -> iroh_relay::server::Access {
        let allowed = match self.node.upgrade() {
            Some(node) => match node.relay_admits(request).await {
                Some(Admitted::Client(hold)) => {
                    let max = node.relay_config().relay_max_clients;
                    let mut counted = self.counted.lock().expect("relay clients");
                    max.is_none_or(|max| counted.len() < max.get())
                        && node.volunteer.usage.bind_held(request, hold)
                        && counted.insert(request.connection_id())
                }
                Some(Admitted::Member) => node.volunteer.usage.bind(request),
                None => false,
            },
            None => false,
        };
        if allowed {
            iroh_relay::server::Access::Allow
        } else {
            tracing::debug!(endpoint = %request.endpoint_id().fmt_short(), "relay refused an endpoint");
            iroh_relay::server::Access::Deny {
                reason: Some("not allowed on this relay".into()),
            }
        }
    }

    fn on_disconnect(
        &self,
        _endpoint: iroh::EndpointId,
        connection: iroh_relay::server::ConnectionId,
    ) {
        self.counted
            .lock()
            .expect("relay clients")
            .remove(&connection);
    }
}

/// Who the relay this Node runs admitted.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Admitted {
    /// This Node or a member Node, which count toward no limit.
    Member,
    /// Anyone else, under the grant's hold when a grant admitted it.
    Client(Option<net::relay::Hold>),
}

impl Runtime {
    pub(crate) async fn network_id(&self) -> Result<String> {
        Ok(self.membership_state().await?.genesis.network_id)
    }

    pub(crate) async fn member_node(&self, device: &str) -> Result<String> {
        let network = self.membership_state().await?.genesis.network_id;
        let net_owned = network.clone();
        let dev_owned = device.to_owned();
        self.store
            .read("peers.authorize_node", move |s| {
                s.authorize_node(&net_owned, &dev_owned)
            })
            .await?;
        Ok(network)
    }

    /// `None` when the relay refuses the request's device; a client counts toward
    /// `relay_max_clients`.
    async fn relay_admits(&self, request: &iroh_relay::server::ClientRequest) -> Option<Admitted> {
        let device = net::device_id(&request.endpoint_id());
        let relay = self.relay_config();
        if relay.relay_blocked.contains(&device) {
            return None;
        }
        if self.identity.device_id().is_ok_and(|own| own == device)
            || self.member_node(&device).await.is_ok()
        {
            return Some(Admitted::Member);
        }
        // An open relay admits everyone, so no grant limits what it does.
        if relay.relay_open {
            return Some(Admitted::Client(None));
        }
        let granted = match request.auth_token() {
            Some(token) if RelayGrant::is_grant(&token) => {
                return self
                    .grant_admits(&token, &device)
                    .await
                    .map(|hold| Admitted::Client(Some(hold)));
            }
            Some(token) => {
                relay
                    .relay_operator_token
                    .as_ref()
                    .is_some_and(|operator| net::same_token(&token, operator))
                    || {
                        let token = token.to_owned();
                        self.store
                            .read("peers.relay_token_open", move |store| {
                                store.relay_token_open(&token, &device)
                            })
                            .await
                    }
                    .unwrap_or(false)
            }
            None => false,
        };
        granted.then_some(Admitted::Client(None))
    }

    async fn removed_here(&self, device: &str) -> bool {
        let Ok(state) = self.membership_state().await else {
            return false;
        };
        state
            .project()
            .is_ok_and(|view| view.revocation(device).is_some())
    }

    pub(crate) async fn start_network(self: &Arc<Self>) -> Result<()> {
        let net = Arc::new(
            Net::bind(
                &self.identity.secret_key_hex,
                &self.config.network,
                self.config.listen.port(),
                vec![],
            )
            .await?,
        );
        ensure!(self.net.set(net.clone()).is_ok(), "network already started");
        if let Ok(state) = self.membership_state().await {
            let view = state.project()?;
            for signed in self
                .store
                .read("peers.restore", |s| s.address_book())
                .await?
            {
                if let Ok(record) = signed.open(&state.genesis.network_id)
                    && record.device_id != self.identity.device_id()?
                    && view.node(&record.device_id).is_ok()
                {
                    net.learn_member(&record).await;
                }
            }
        }
        // Only an explicit relay_listen starts a relay. Gateway forwarding never admits relay clients.
        self.start_relay().await?;
        // Discovery has its own network and signed public records. Joining it neither grants
        // personal membership nor authorizes ticket execution.
        let config = &self.config.network.mesh;
        if config.enabled {
            match net
                .start_mesh(config, &self.data_dir.join("mesh.sqlite3"))
                .await
            {
                Ok(()) => {
                    if let Some(mesh) = net.mesh() {
                        mesh.set_roles(self.mesh_roles());
                    }
                }
                Err(error) => {
                    tracing::warn!(event = "mesh.off", %error, "mesh discovery is unavailable")
                }
            }
        }
        let router = self.start_peer_protocols(net).await?;
        *self.router.lock().await = Some(router);
        Ok(())
    }

    pub(crate) async fn start_peer_protocols(self: &Arc<Self>, net: Arc<Net>) -> Result<Router> {
        let weak = Arc::downgrade(self);
        let mut router = Router::builder(net.endpoint.clone())
            .accept(
                net::SYNC,
                Inbound {
                    node: weak.clone(),
                    alpn: net::SYNC,
                },
            )
            .accept(
                net::RPC,
                Inbound {
                    node: weak.clone(),
                    alpn: net::RPC,
                },
            )
            .accept(
                net::JOIN,
                Inbound {
                    node: weak.clone(),
                    alpn: net::JOIN,
                },
            )
            .accept(
                net::CLIENT,
                Inbound {
                    node: weak.clone(),
                    alpn: net::CLIENT,
                },
            )
            .accept(
                net::MCP,
                Inbound {
                    node: weak.clone(),
                    alpn: net::MCP,
                },
            )
            .accept(
                net::SERVICE,
                Inbound {
                    node: weak,
                    alpn: net::SERVICE,
                },
            );
        if let Some(mesh) = net.mesh() {
            router = mesh.accept(router);
        }
        Ok(router.spawn())
    }

    async fn accept_connection(
        self: Arc<Self>,
        alpn: &'static [u8],
        connection: Connection,
    ) -> Result<()> {
        let remote = net::device_id(&connection.remote_id());
        if alpn == net::SERVICE {
            return self.delivery.serve(self.clone(), connection).await;
        }
        if alpn == net::JOIN {
            return crate::client::serve_join(self, connection, remote).await;
        }
        if alpn == net::CLIENT {
            return crate::client::serve_forwarded(self, connection).await;
        }
        if alpn == net::MCP {
            return self.serve_mcp_forwarded(connection).await;
        }
        let network = match self.member_node(&remote).await {
            Ok(network) => network,
            Err(_) if alpn == net::SYNC && self.removed_here(&remote).await => {
                let network = self.membership_state().await?.genesis.network_id;
                let peer = self
                    .removed_sync_limits
                    .peers
                    .for_peer(connection.remote_id());
                let limit = (
                    self.removed_sync_limits.open.clone(),
                    peer.slots.clone(),
                    REMOVED_SYNC_TIMEOUT,
                );
                let node = Arc::downgrade(&self);
                net::serve_streams_within(
                    connection,
                    Some(limit),
                    REMOVED_SYNC_BYTES,
                    move |request: Value| {
                        let (node, network) = (node.clone(), network.clone());
                        async move {
                            ensure!(
                                request["network_id"].as_str() == Some(network.as_str()),
                                "wrong personal network"
                            );
                            let node = node.upgrade().context("Node stopped")?;
                            ensure!(
                                matches!(request["type"].as_str(), Some("hello" | "membership")),
                                "removed Nodes only exchange membership"
                            );
                            if request["type"] == "membership" {
                                let incoming: NetworkState =
                                    serde_json::from_value(request["state"].clone())
                                        .context("invalid membership")?;
                                let local = node.membership_state().await?;
                                let state = NetworkState {
                                    events: incoming.events,
                                    ..local
                                };
                                if let Err(error) = node.install_membership(state).await {
                                    tracing::debug!(%error, "ignored a removed Node's history");
                                }
                            }
                            let state = node.membership_state().await?;
                            ensure!(
                                serde_json::to_vec(&state)?.len() <= REMOVED_SYNC_BYTES,
                                "removal evidence exceeds the recovery sync limit"
                            );
                            Ok(json!({"type": "revoked", "network_id": network, "state": state}))
                        }
                    },
                )
                .await;
                return Ok(());
            }
            Err(error) => {
                connection.close(1u32.into(), b"not a member Node of this personal network");
                let outsider = !self.has_membership().await?
                    || self
                        .membership_state()
                        .await?
                        .project()?
                        .node(&remote)
                        .is_err();
                return if outsider { Ok(()) } else { Err(error) };
            }
        };
        let watched = connection.clone();
        let node = self.clone();
        net::serve_streams(connection, move |request: Value| {
            let (node, connection, network, remote) = (
                node.clone(),
                watched.clone(),
                network.clone(),
                remote.clone(),
            );
            async move {
                if request["network_id"].as_str() != Some(network.as_str()) {
                    connection.close(2u32.into(), b"wrong personal network");
                    bail!("wrong personal network");
                }
                let net_auth = network.clone();
                let rem_auth = remote.clone();
                node.store
                    .read("peers.authorize_node", move |s| {
                        s.authorize_node(&net_auth, &rem_auth)
                    })
                    .await?;
                if alpn == net::SYNC {
                    node.handle_sync(&network, &remote, &request).await
                } else {
                    node.handle_rpc(&network, &remote, &request).await
                }
            }
        })
        .await;
        Ok(())
    }

    pub(crate) fn wake_sync(&self, peer: &str) {
        let _ = peer;
        self.sync_wakeup.notify_one();
    }

    /// A peer announcing a new boot has restarted. Its old connections are dropped here, before
    /// any caller can show it online, so the next request dials the new process.
    fn note_boot(&self, peer: &str, message: &Value, current: Option<&Connection>) {
        let Some(boot) = message["boot"].as_str() else {
            return;
        };
        let mut peers = self.sync_peers.lock().expect("sync peers");
        let known = &mut peers.entry(peer.to_owned()).or_default().boot;
        if known.as_deref() == Some(boot) {
            return;
        }
        let restarted = known.replace(boot.to_owned()).is_some();
        if restarted {
            // Still under the lock: a concurrent exchange must not pass this point early.
            if let Ok(net) = self.net() {
                net.peer_restarted(peer, current);
            }
            self.wake_sync(peer);
        }
    }

    pub(crate) async fn member_peers(&self) -> Result<(String, Vec<String>)> {
        let state = self.membership_state().await?;
        let self_id = self.identity.device_id()?;
        let peers = super::active_member_nodes(&state)?
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| id != &self_id)
            .collect();
        Ok((state.genesis.network_id, peers))
    }

    /// Prefer direct QUIC when available, otherwise outbound gateway attach if connected.
    /// NEVER fall back across transports once request bytes were sent (`sent == true`).
    pub(crate) async fn peer_transport_request(
        &self,
        target: &str,
        alpn: &'static [u8],
        request: &Value,
        timeout: Duration,
        after_send: fn(anyhow::Error) -> anyhow::Error,
    ) -> Result<(Value, Option<Connection>)> {
        let maybe_net = self.net().ok();
        let direct = maybe_net
            .is_some_and(|net| matches!(net.link(target).0, Some(crate::net::PathKind::Direct)));
        if !direct && self.gateway_client.is_connected() {
            let (result, sent) = self
                .gateway_client
                .peer_request(&self.identity, target, alpn, request, timeout)
                .await;
            match result {
                Ok(value) => return Ok((value, None)),
                Err(error) if sent => return Err(net::after_peer_send(error, after_send)),
                Err(_) => {}
            }
        }
        let net = maybe_net.context("node network unavailable")?;
        let (value, conn) = net
            .request_with_connection(target, alpn, request, timeout, after_send)
            .await?;
        Ok((value, Some(conn)))
    }

    pub(crate) async fn handle_gateway_peer_request(
        self: &Arc<Self>,
        alpn: &[u8],
        origin: &str,
        request: &Value,
    ) -> Result<Value> {
        let network = field(request, "network_id")?;
        let state = self.membership_state().await?;
        ensure!(
            state.genesis.network_id == network,
            "peer request belongs to another network"
        );
        let view = state.project()?;
        let removed_here = view.revocation(origin).is_some();
        if !removed_here {
            view.node(origin)?;
        }
        if removed_here {
            ensure!(
                alpn == net::SYNC
                    && matches!(request["type"].as_str(), Some("hello" | "membership")),
                "removed peer is restricted to membership sync"
            );
            let _open = self
                .removed_sync_limits
                .open
                .clone()
                .try_acquire_owned()
                .map_err(|_| anyhow::anyhow!("removed peer sync limit reached"))?;
            let remote_ep = net::endpoint_id(origin)?;
            let peer_quota = self.removed_sync_limits.peers.for_peer(remote_ep);
            let _peer = peer_quota
                .slots
                .clone()
                .try_acquire_owned()
                .map_err(|_| anyhow::anyhow!("removed peer sync already in progress"))?;
            let raw_len = serde_json::to_vec(request)?.len();
            ensure!(
                raw_len <= REMOVED_SYNC_BYTES,
                "removed peer sync payload too large"
            );
            return tokio::time::timeout(REMOVED_SYNC_TIMEOUT, async {
                if request["type"] == "membership" {
                    let incoming: NetworkState = serde_json::from_value(request["state"].clone())
                        .context("invalid membership")?;
                    ensure!(
                        incoming.genesis.network_id == network,
                        "wrong membership network"
                    );
                    self.install_membership(incoming).await?;
                }
                let state = self.membership_state().await?;
                Ok(json!({"type": "revoked", "network_id": network, "state": state}))
            })
            .await
            .context("removed peer sync timed out")?;
        }
        match alpn {
            net::SYNC => self.handle_sync(network, origin, request).await,
            net::RPC => self.handle_rpc(network, origin, request).await,
            _ => bail!("unsupported peer ALPN"),
        }
    }

    async fn handle_sync(&self, network: &str, origin: &str, input: &Value) -> Result<Value> {
        self.note_boot(origin, input, None);
        match field(input, "type")? {
            "hello" => {
                self.note_peer_reachability(network, origin, true);
                let ours = self.hello(network).await?;
                let theirs: BTreeMap<String, (u64, String)> =
                    serde_json::from_value(input["vector"].clone()).context("invalid vector")?;
                let behind = {
                    let net_owned = network.to_owned();
                    self.store
                        .read("peers.behind", move |s| {
                            let local = s.ticket_heads(&net_owned)?;
                            Ok(theirs.iter().any(|(author, (seq, _))| {
                                local.get(author).map_or(0, |h| h.0) < *seq
                            }))
                        })
                        .await?
                };
                if behind || input["membership"] != ours["membership"] {
                    self.wake_sync(origin);
                }
                Ok(ours)
            }
            "membership" => {
                let incoming: NetworkState =
                    serde_json::from_value(input["state"].clone()).context("invalid membership")?;
                ensure!(
                    incoming.genesis.network_id == network,
                    "wrong membership network"
                );
                self.install_membership(incoming).await?;
                Ok(json!({"state": self.sync_membership(network, origin).await?}))
            }
            "pull" => {
                let author = field(input, "author")?;
                let from = input["from_seq"].as_u64().context("from_seq is required")?;
                let limit = input["limit"]
                    .as_u64()
                    .unwrap_or(crate::store::MAX_PULL_ENTRIES as u64)
                    as usize;
                let net_owned = network.to_owned();
                let author_owned = author.to_owned();
                let events = self
                    .store
                    .read("peers.ticket_pull", move |s| {
                        s.ticket_entries_from(&net_owned, &author_owned, from.max(1), limit)
                    })
                    .await?;
                Ok(json!({"author": author, "events": events}))
            }
            "have" => {
                let author = field(input, "author")?;
                let seq = input["seq"].as_u64().context("seq is required")?;
                let net_owned = network.to_owned();
                let local = self
                    .store
                    .read("peers.ticket_heads", move |s| s.ticket_heads(&net_owned))
                    .await?;
                if local.get(author).map_or(0, |h| h.0) < seq {
                    self.wake_sync(origin);
                }
                Ok(json!({ "boot": self.boot }))
            }
            _ => bail!("unknown sync request"),
        }
    }

    async fn handle_rpc(
        self: &Arc<Self>,
        network: &str,
        origin: &str,
        input: &Value,
    ) -> Result<Value> {
        let view = self.membership_state().await?.project()?;
        view.node(origin)?;
        let kind = field(input, "type")?;
        let _work = (!matches!(
            kind,
            "capabilities"
                | "read_logs"
                | "read_health"
                | "addresses"
                | "ticket_logs"
                | "ticket_received"
                | "check_draft_target"
        ))
        .then(|| self.maintenance.enter())
        .transpose()?;
        let ensure_peer_manager = |subject: &str| -> Result<()> {
            if subject != origin && !view.member(subject).is_ok_and(|m| m.manage) {
                bail!("caller is not authorized to perform this management RPC");
            }
            Ok(())
        };
        match kind {
            "capabilities" => Ok(self.capabilities().await),
            "read_logs" => {
                let (dir, args) = (self.data_dir.clone(), input["args"].clone());
                tokio::task::spawn_blocking(move || super::health::read_logs(&dir, &args)).await?
            }
            "read_health" => self.read_health().await,
            "addresses" => {
                let exchange = AddressExchange::decode(input)?;
                self.merge_addresses(network, exchange.records).await?;
                Ok(serde_json::to_value(AddressExchange {
                    records: self.entrances().await?,
                })?)
            }
            "join_changed" => {
                self.publish_reread(network);
                Ok(json!({}))
            }
            "pending_joins" => {
                let admin = field(input, "admin")?.to_owned();
                ensure_peer_manager(&admin)?;
                let reqs = self
                    .store
                    .read("peers.pending_joins", move |s| s.pending_joins(&admin))
                    .await?;
                Ok(json!({"requests": reqs}))
            }
            "approve_join" => {
                let admin = field(input, "admin")?;
                ensure_peer_manager(admin)?;
                crate::client::approve_join(self, admin, &input["params"]).await
            }
            "bot_decide" => {
                self.forwarded_bot_decision(
                    network,
                    input["request"].clone(),
                    serde_json::from_value(input["review"].clone())?,
                )
                .await
            }
            "check_draft_target" => {
                self.check_bot_target(
                    field(input, "cwd")?,
                    field(input, "agent")?,
                    input["model"].as_str(),
                    input["bound_cwd"].as_str(),
                )
                .await?;
                Ok(json!({"ready":true}))
            }
            "ticket_received" => {
                let target = self.identity.device_id()?;
                let ticket = self
                    .ticket_receipt(network, &target, field(input, "call_ref")?)
                    .await?;
                Ok(json!({"ticket":ticket}))
            }
            "ticket_dispatch" => {
                let dispatcher = input["dispatcher"].as_str().unwrap_or(origin).to_owned();
                let params = super::tickets::TicketCreateParams {
                    title: field(input, "title")?.to_owned(),
                    prompt: field(input, "prompt")?.to_owned(),
                    cwd: field(input, "cwd")?.to_owned(),
                    target_node: Some(self.identity.device_id()?),
                    agent: input["agent"].as_str().map(str::to_owned),
                    model: input["model"].as_str().map(str::to_owned),
                    effort: input["effort"].as_str().map(str::to_owned),
                    isolation: input["isolation"].as_str().map(str::to_owned),
                    call_ref: Some(field(input, "call_ref")?.to_owned()),
                };
                let call_ref = params.call_ref.clone().unwrap();
                let detail = self
                    .accept_local_ticket(network, &dispatcher, call_ref, params)
                    .await?;
                Ok(serde_json::to_value(detail)?)
            }
            "ticket_cancel" => {
                let ticket_id = field(input, "ticket_id")?;
                validate_ticket_id(ticket_id).map_err(anyhow::Error::msg)?;
                let existing = self.ticket_get(network, ticket_id).await?;
                ensure!(
                    existing.target_node == self.identity.device_id()?,
                    "ticket does not belong to this Node"
                );
                let cancelled_by = input["cancelled_by"].as_str().unwrap_or(origin);
                let reason = input["reason"].as_str().map(str::to_owned);
                let detail = self
                    .cancel_local_ticket(network, cancelled_by, ticket_id, reason)
                    .await?;
                Ok(serde_json::to_value(detail)?)
            }
            "ticket_logs" => {
                let ticket_id = field(input, "ticket_id")?;
                let offset = input["offset"].as_u64();
                let limit = input["limit"].as_u64().map(|n| n as usize);
                let tail = input["tail"].as_bool().unwrap_or(false);
                let res = self
                    .ticket_logs(network, ticket_id, offset, limit, tail)
                    .await?;
                Ok(serde_json::to_value(res)?)
            }
            "node_chat" => {
                let req: NodeChatRequest = serde_json::from_value(input["request"].clone())
                    .context("invalid node_chat")?;
                let res = self.run_local_stateless_chat(network, req).await?;
                Ok(serde_json::to_value(res)?)
            }
            "node_settings" => {
                if let Some(subject) = input["subject"].as_str() {
                    ensure_peer_manager(subject)?;
                }
                self.node_settings().await
            }
            "configure_node" => {
                let settings: NodeSettings = serde_json::from_value(input["settings"].clone())
                    .context("invalid Node settings")?;
                let subject = input["subject"].as_str().unwrap_or(origin);
                ensure_peer_manager(subject)?;
                self.configure_node(settings, subject, None).await
            }
            "configure_provider" => {
                let change: super::settings::ProviderChange =
                    serde_json::from_value(input["change"].clone())
                        .context("invalid provider settings")?;
                let subject = input["subject"].as_str().unwrap_or(origin);
                ensure_peer_manager(subject)?;
                self.configure_provider(change, subject, None).await
            }
            "probe_providers" => {
                if let Some(subject) = input["subject"].as_str() {
                    ensure_peer_manager(subject)?;
                }
                let provider = input["provider"].as_str();
                self.probe_local_providers(provider).await
            }
            _ => bail!("unknown peer request '{kind}'"),
        }
    }

    async fn sync_membership(&self, network: &str, recipient: &str) -> Result<NetworkState> {
        let state = self.membership_state().await?;
        ensure!(
            state.genesis.network_id == network,
            "wrong personal network"
        );
        state.project()?.node(recipient)?;
        Ok(state)
    }

    async fn hello(&self, network: &str) -> Result<Value> {
        let state = self.membership_state().await?;
        let net_owned = network.to_owned();
        let heads = self
            .store
            .read("peers.hello", move |s| s.ticket_heads(&net_owned))
            .await?;
        Ok(json!({
            "type": "hello",
            "network_id": network,
            "vector": heads,
            "boot": self.boot,
            "membership_epoch": state.epoch(),
            "membership": membership_digest(&state)?,
        }))
    }

    async fn pull_tickets(
        &self,
        network: &str,
        peer: &str,
        author: &str,
        from_seq: u64,
        limit: usize,
    ) -> Result<Vec<SignedEntry>> {
        let (reply, _) = self
            .peer_transport_request(
                peer,
                net::SYNC,
                &json!({
                    "type": "pull",
                    "network_id": network,
                    "author": author,
                    "from_seq": from_seq,
                    "limit": limit,
                }),
                PEER_TIMEOUT,
                std::convert::identity,
            )
            .await?;
        Ok(serde_json::from_value(reply["events"].clone())?)
    }

    pub(crate) async fn sync_peer_events(
        self: &Arc<Self>,
        network: &str,
        peer: &str,
    ) -> Result<bool> {
        let ours = self.hello(network).await?;
        let answer = self
            .peer_transport_request(
                peer,
                net::SYNC,
                &ours,
                PROBE_TIMEOUT,
                std::convert::identity,
            )
            .await;
        self.note_peer_answer(network, peer, &answer);
        let (theirs, connection) = answer?;
        if let Some(connection) = connection {
            self.watch_peer_link(network, peer, connection);
        }
        if theirs["type"] == "revoked" {
            let incoming: NetworkState = serde_json::from_value(theirs["state"].clone())?;
            ensure!(incoming.genesis.network_id == network, "wrong network");
            self.install_membership(incoming).await?;
            return Ok(false);
        }
        ensure!(
            theirs["network_id"].as_str() == Some(network),
            "peer answered for another personal network"
        );
        if theirs["membership"] != ours["membership"] {
            let state = self.sync_membership(network, peer).await?;
            let (reply, _) = self
                .peer_transport_request(
                    peer,
                    net::SYNC,
                    &json!({"type": "membership", "network_id": network, "state": state}),
                    PEER_TIMEOUT,
                    std::convert::identity,
                )
                .await?;
            let incoming: NetworkState = serde_json::from_value(reply["state"].clone())?;
            self.install_membership(incoming).await?;
        }
        // The invite is only a first contact. Both live endpoints need the signed return route.
        if let Err(error) = self.exchange_addresses(network, peer).await {
            tracing::debug!(%error, "member address exchange pending");
        }
        let vector: BTreeMap<String, (u64, String)> =
            serde_json::from_value(theirs["vector"].clone()).context("invalid peer vector")?;
        let net_owned = network.to_owned();
        let mut local_heads = self
            .store
            .read("peers.ticket_heads", move |s| s.ticket_heads(&net_owned))
            .await?;
        let mut changed = false;
        for (author, (seq, _)) in &vector {
            loop {
                let local = local_heads.get(author).map_or(0, |h| h.0);
                if local >= *seq {
                    break;
                }
                let entries = self
                    .pull_tickets(
                        network,
                        peer,
                        author,
                        local + 1,
                        crate::store::MAX_PULL_ENTRIES,
                    )
                    .await?;
                if entries.is_empty() {
                    break;
                }
                let net_ingest = network.to_owned();
                let outcome = self
                    .store
                    .call("peers.ingest_tickets", move |s| {
                        s.ingest_ticket_entries(&net_ingest, &entries)
                    })
                    .await?;
                if outcome.stored.is_empty() {
                    break;
                }
                for verified in outcome.stored {
                    let e = local_heads
                        .entry(verified.entry.author)
                        .or_insert((0, verified.hash.clone()));
                    if verified.entry.seq > e.0 {
                        *e = (verified.entry.seq, verified.hash);
                    }
                }
                changed = true;
            }
        }
        let returned = {
            let mut peers = self.sync_peers.lock().expect("sync peers");
            let state = peers.entry(peer.to_owned()).or_default();
            let was_online = state.recently_synced(now_ms());
            state.last_synced_at_ms = Some(now_ms());
            !was_online
        };
        if changed || returned {
            self.publish_reread(network);
        }
        if let Ok((caps, _)) = self
            .peer_transport_request(
                peer,
                net::RPC,
                &json!({ "type": "capabilities", "network_id": network }),
                PROBE_TIMEOUT,
                std::convert::identity,
            )
            .await
            && caps.is_object()
            && serde_json::to_vec(&caps).is_ok_and(|b| b.len() <= 64 * 1024)
        {
            let peer_owned = peer.to_owned();
            let _ = self
                .store
                .call("peers.keep_caps", move |s| {
                    s.keep_peer_capabilities(&peer_owned, &caps)
                })
                .await;
        }
        Ok(changed)
    }

    pub(super) async fn refresh_own_address(&self, network: &str) -> Result<()> {
        let endpoint = self.net()?.addr();
        let identity = self.identity.clone();
        let device_id = identity.device_id()?;
        let gateway_url = (self.config.web_enabled && !self.config.public_url.is_empty())
            .then(|| self.config.public_url.clone());
        let relay = self.relay_config().own_relay()?.map(|url| url.to_string());
        let network = network.to_owned();
        self.store
            .call("peers.publish_address", move |s| {
                let previous = s
                    .address_book()?
                    .into_iter()
                    .filter_map(|signed| signed.open(&network).ok())
                    .find(|record| record.device_id == device_id);
                if previous.as_ref().is_some_and(|r| {
                    r.endpoint == endpoint && r.gateway_url == gateway_url && r.relay == relay
                }) {
                    return Ok(());
                }
                let seq = previous
                    .map_or(0, |r| r.seq.saturating_add(1))
                    .max(now_ms() as u64);
                let record = AddressRecord {
                    version: 1,
                    network_id: network,
                    device_id,
                    seq,
                    endpoint,
                    gateway_url,
                    relay,
                };
                let payload = serde_json::to_string(&record)?;
                let signed = SignedAddress {
                    signature: identity.sign_payload(net::ADDRESS_DOMAIN, payload.as_bytes())?,
                    payload,
                };
                signed.open(&record.network_id)?;
                s.save_address(&record.network_id, &record, &signed)?;
                Ok(())
            })
            .await
    }

    async fn exchange_addresses(&self, network: &str, peer: &str) -> Result<()> {
        let request =
            json!({"type":"addresses","network_id":network,"records":self.entrances().await?});
        let (reply, _) = self
            .peer_transport_request(
                peer,
                net::RPC,
                &request,
                PROBE_TIMEOUT,
                std::convert::identity,
            )
            .await?;
        self.merge_addresses(network, AddressExchange::decode(&reply)?.records)
            .await
    }

    pub(crate) async fn merge_addresses(
        &self,
        network: &str,
        records: Vec<SignedAddress>,
    ) -> Result<()> {
        let state = self.membership_state().await?;
        ensure!(
            network == state.genesis.network_id,
            "wrong network for addresses"
        );
        let view = state.project()?;
        let local = self.identity.device_id()?;
        let mut learned = false;
        for signed in records.into_iter().take(MAX_ADDRESS_RECORDS) {
            let Ok(record) = signed.open(network) else {
                continue;
            };
            if record.device_id == local || view.node(&record.device_id).is_err() {
                continue;
            }
            let saved = record.clone();
            let changed = self
                .store
                .call("peers.save_address", move |s| {
                    s.save_address(&saved.network_id, &saved, &signed)
                })
                .await?;
            if changed {
                // A foreground join can use a temporary endpoint with no running Node.
                // The next normal startup restores these signed addresses from the store.
                if let Ok(net) = self.net() {
                    net.learn_member(&record).await;
                }
                learned = true;
            }
        }
        if learned {
            self.wake_sync_all();
        }
        Ok(())
    }

    pub(crate) async fn create_operator_invite(&self) -> Result<Value> {
        use rand::{RngCore, rngs::OsRng};
        use vibeface_secure::join::{INVITE_DOMAIN, InviteRecord, TICKET_LIFETIME_MS, Ticket};

        let device_id = self.identity.device_id()?;
        let network_id = self.membership_state().await?.genesis.network_id;
        let mut secret = [0u8; 32];
        OsRng.fill_bytes(&mut secret);
        let expires_at_ms = now_ms() + TICKET_LIFETIME_MS;
        let mut record = InviteRecord {
            network_id,
            invite_hash: vibeface_secure::join::invite_hash(&secret),
            issuer: device_id.clone(),
            expires_at_ms,
            signature: String::new(),
        };
        record.signature = self
            .identity
            .sign_payload(INVITE_DOMAIN, &record.signing_payload()?)?;
        let entry = self.share_link()?;
        let link = Ticket::new(entry.clone(), secret)?.link()?;
        let join_id = self
            .store
            .call("register_node_invite", move |store| {
                store.register_node_invite(&record, &device_id)
            })
            .await?;
        Ok(json!({
            "join_id": join_id,
            "link": link,
            "entry": entry.to_string(),
            "expires_at_ms": expires_at_ms,
            "single_use": true,
            "expires_in_seconds": TICKET_LIFETIME_MS / 1000,
        }))
    }

    pub(crate) async fn operator_pending_joins(&self) -> Result<Value> {
        let device_id = self.identity.device_id()?;
        let requests = self
            .store
            .call("operator_pending_joins", move |store| {
                store.operator_pending_joins(&device_id)
            })
            .await?;
        Ok(json!({ "requests": requests }))
    }

    pub(crate) async fn member_gateway_origin(&self, origin: &str) -> bool {
        let Ok(state) = self.membership_state().await else {
            return false;
        };
        let network = state.genesis.network_id;
        self.store
            .read("peers.address_book", move |s| s.address_book())
            .await
            .is_ok_and(|entrances| {
                entrances.iter().any(|signed| {
                    signed
                        .open(&network)
                        .ok()
                        .and_then(|record| record.gateway_url)
                        .and_then(|url| reqwest::Url::parse(&url).ok())
                        .is_some_and(|url| {
                            url.origin()
                                .ascii_serialization()
                                .eq_ignore_ascii_case(origin)
                        })
                })
            })
    }

    pub(crate) async fn run_sync_loop(self: Arc<Self>) {
        tokio::join!(self.clone().run_liveness_loop(), self.run_hello_loop());
    }

    async fn run_hello_loop(self: Arc<Self>) {
        let mut tick = tokio::time::interval(HELLO_INTERVAL);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                _ = self.sync_wakeup.notified() => {}
            }
            let Ok((network, peers)) = self.member_peers().await else {
                continue;
            };
            for peer in peers {
                let node = self.clone();
                let net_owned = network.clone();
                match tokio::time::timeout(PEER_TIMEOUT, node.sync_peer_events(&net_owned, &peer))
                    .await
                {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => {
                        tracing::debug!(event = "sync.failed", error = %crate::logging::scrub(&error.to_string()), "could not synchronize signed history")
                    }
                    Err(_) => {
                        tracing::debug!(event = "sync.timeout", "signed history sync timed out")
                    }
                }
            }
        }
    }

    pub(crate) async fn relay_grant_for_client(
        &self,
        _network: &str,
        _client_id: &str,
    ) -> Result<Option<RelayGrant>> {
        Ok(None)
    }

    pub(crate) fn join_notice_wait() -> Duration {
        JOIN_NOTICE_WAIT
    }

    pub(crate) async fn probe_local_providers(&self, provider: Option<&str>) -> Result<Value> {
        let mut results = Vec::new();
        let targets: Vec<Provider> = match provider.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => {
                let p: Provider = name
                    .parse()
                    .map_err(|_| anyhow::anyhow!("unknown provider '{name}'"))?;
                vec![p]
            }
            None => Provider::ALL.to_vec(),
        };
        for p in targets {
            results.push(self.refresh_provider_status(p).await);
        }
        Ok(json!({ "providers": results }))
    }
}

mod liveness;

#[cfg(test)]
mod tests;
