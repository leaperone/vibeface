//! Browser and CLI sessions over `/api/client`.
//!
//! Both ends prove their device key inside the Noise handshake. Membership is read again for
//! every request, so a device that joins mid-session gains access and a revoked one loses it.

use crate::command::{
    self, BusinessCommand, BusinessInput, ClientCommand, ClientInput, ClientName, DeliveryCheck,
    Lane, MaintenancePolicy, OperatorPolicy, Params, ReadConsistency, SessionEffect,
};
#[cfg(test)]
use crate::crypto::LocalIdentity;
use crate::{
    identity::{
        AuthorizationView, GovernanceAction, GovernanceEvent, IdentityKind, LAST_MANAGER, Member,
        NO_RECOVERY_WAITING, NetworkState, RECOVERY_SKEW_MS, RootCheckpoint,
        local::{Join, JoinRequest, JoinStatus},
    },
    net::{self, Net, NetworkConfig},
    runtime::{Access, Runtime},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use iroh::{
    EndpointAddr, TransportAddr,
    endpoint::{Connection, ReadExactError, RecvStream, SendStream},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    net::SocketAddr,
    num::NonZeroU32,
    path::Path,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{sync::mpsc, time::Instant};
#[cfg(test)]
use tokio_tungstenite::tungstenite::Message as NativeMessage;
use vibeface_protocol::{
    client_frame::{FrameKind, HEADER_BYTES, decode_header, encode_header},
    valid_business_id,
};
use vibeface_secure::{
    Channel,
    join::{InviteRecord, Ticket, invite_id, join_commit, short_code},
};

mod concurrency;
#[cfg(test)]
mod join_tests;
use concurrency::{Authority, Calls, Pushes};

pub const PROLOGUE: &[u8] = b"vibeface:client:v1";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);
// Subscribed browsers may briefly stop answering heartbeats while in the background.
const SUBSCRIBED_IDLE_TIMEOUT: Duration = Duration::from_secs(180);
const HEARTBEAT: Duration = Duration::from_secs(20);
/// Under the browser's 10-second connect timeout, so the refusal reaches it first.
const FORWARD_DIAL_TIMEOUT: Duration = Duration::from_secs(7);
/// How often a waiting browser hears its place in line; each notice restarts its connect timeout.
const QUEUE_NOTICE: Duration = Duration::from_secs(2);
/// What a waiting browser may send before its turn: its first handshake message.
const QUEUED_FRAMES: usize = 4;
/// All browser, CLI, and forwarded client sessions share one process-wide budget.
pub(crate) static CLIENT_SOCKETS: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(crate::api::MAX_CLIENT_SOCKETS)));

/// Slots only this device's own browsers and CLI may take: members' forwarded streams stop at
/// `MAX_CLIENT_SOCKETS - LOCAL_CLIENT_RESERVE`, so they cannot lock the owner out.
const LOCAL_CLIENT_RESERVE: usize = 32;

pub(crate) fn try_client_slot(
    semaphore: &Arc<tokio::sync::Semaphore>,
) -> Option<tokio::sync::OwnedSemaphorePermit> {
    semaphore.clone().try_acquire_owned().ok()
}

fn try_forwarded_slot(
    semaphore: &Arc<tokio::sync::Semaphore>,
    reserve: usize,
) -> Option<tokio::sync::OwnedSemaphorePermit> {
    if semaphore.available_permits() <= reserve {
        return None;
    }
    try_client_slot(semaphore)
}
/// Sessions from devices that are not members yet (joining, recovering) share a few slots and
/// close after `GUEST_LIFETIME`, longer than an invite lives.
static GUESTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(32);
const GUEST_LIFETIME: Duration = Duration::from_secs(15 * 60);

#[cfg(test)]
type NativeSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// A client channel: the browser's WebSocket, the CLI's, or a stream another Gateway forwards
/// over `vibeface/client/1`. Forwarded frames are `tag ‖ u32 length ‖ bytes`.
pub enum ClientSocket {
    Server(Box<WebSocket>),
    #[cfg(test)]
    Client(Box<NativeSocket>),
    Forwarded(Box<Forwarded>),
    Gateway(Box<crate::net::gateway::GatewayClientStream>),
}

pub struct Forwarded {
    send: SendStream,
    frames: mpsc::Receiver<Result<Message>>,
    reader: tokio::task::JoinHandle<()>,
}
impl Drop for Forwarded {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl ClientSocket {
    pub fn server(socket: WebSocket) -> Self {
        Self::Server(Box::new(socket))
    }

    fn forwarded(send: SendStream, mut recv: RecvStream) -> Self {
        let (frames, receiver) = mpsc::channel(16);
        let reader = tokio::spawn(async move {
            loop {
                let frame = match read_forwarded(&mut recv).await {
                    Ok(Some(frame)) => Ok(frame),
                    Ok(None) => return,
                    Err(error) => Err(error),
                };
                let failed = frame.is_err();
                if frames.send(frame).await.is_err() || failed {
                    return;
                }
            }
        });
        Self::Forwarded(Box::new(Forwarded {
            send,
            frames: receiver,
            reader,
        }))
    }

    /// Cancel-safe, so callers may race it in `select!`.
    pub async fn next(&mut self) -> Option<Result<Message>> {
        match self {
            Self::Server(socket) => socket.next().await.map(|frame| frame.map_err(Into::into)),
            #[cfg(test)]
            Self::Client(socket) => loop {
                let frame = match socket.next().await? {
                    Ok(frame) => frame,
                    Err(error) => return Some(Err(error.into())),
                };
                return Some(Ok(match frame {
                    NativeMessage::Text(text) => Message::Text(text.as_str().to_owned().into()),
                    NativeMessage::Binary(bytes) => Message::Binary(bytes),
                    NativeMessage::Ping(bytes) => Message::Ping(bytes),
                    NativeMessage::Pong(bytes) => Message::Pong(bytes),
                    NativeMessage::Close(_) => Message::Close(None),
                    NativeMessage::Frame(_) => continue,
                }));
            },
            Self::Forwarded(forwarded) => forwarded.frames.recv().await,
            Self::Gateway(stream) => stream.next().await,
        }
    }

    pub async fn send(&mut self, message: Message) -> Result<()> {
        match self {
            Self::Server(socket) => socket.send(message).await.map_err(Into::into),
            #[cfg(test)]
            Self::Client(socket) => socket
                .send(match message {
                    Message::Text(text) => NativeMessage::Text(text.as_str().to_owned().into()),
                    Message::Binary(bytes) => NativeMessage::Binary(bytes),
                    Message::Ping(bytes) => NativeMessage::Ping(bytes),
                    Message::Pong(bytes) => NativeMessage::Pong(bytes),
                    Message::Close(_) => NativeMessage::Close(None),
                })
                .await
                .map_err(Into::into),
            Self::Forwarded(forwarded) => {
                let (kind, bytes): (_, &[u8]) = match &message {
                    Message::Binary(bytes) => (FrameKind::Binary, bytes),
                    Message::Text(text) => (FrameKind::Text, text.as_str().as_bytes()),
                    Message::Ping(bytes) => (FrameKind::Ping, bytes),
                    Message::Pong(bytes) => (FrameKind::Pong, bytes),
                    Message::Close(_) => {
                        forwarded.send.finish().ok();
                        return Ok(());
                    }
                };
                let header = encode_header(kind, bytes.len())?;
                let mut frame = Vec::with_capacity(HEADER_BYTES + bytes.len());
                frame.extend_from_slice(&header);
                frame.extend_from_slice(bytes);
                forwarded
                    .send
                    .write_all(&frame)
                    .await
                    .map_err(|error| anyhow!("forwarded client stream failed: {error}"))
            }
            Self::Gateway(stream) => stream.send(message).await,
        }
    }
}

async fn read_forwarded(recv: &mut RecvStream) -> Result<Option<Message>> {
    let mut header = [0; HEADER_BYTES];
    match recv.read_exact(&mut header).await {
        Ok(()) => {}
        Err(ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(error) => bail!("forwarded client stream failed: {error}"),
    }
    let header = decode_header(header)?;
    let mut bytes = vec![0; header.payload_len()];
    recv.read_exact(&mut bytes)
        .await
        .map_err(|error| anyhow!("forwarded client stream failed: {error}"))?;
    let kind = header
        .kind()
        .map_err(|_| anyhow!("unknown forwarded client frame"))?;
    Ok(Some(match kind {
        FrameKind::Binary => Message::Binary(bytes.into()),
        FrameKind::Text => Message::Text(String::from_utf8(bytes)?.into()),
        FrameKind::Ping => Message::Ping(bytes.into()),
        FrameKind::Pong => Message::Pong(bytes.into()),
    }))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireRequest {
    id: String,
    method: String,
    #[serde(default)]
    params: Value,
}
struct Request {
    id: String,
    input: ClientInput,
}
impl WireRequest {
    fn decode(self) -> Result<Request> {
        validate_request(&self)?;
        Ok(Request {
            id: self.id,
            input: command::decode_client(&self.method, Params::new(self.params)?),
        })
    }
}

#[derive(Serialize)]
struct Response {
    id: String,
    result: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<&'static str>,
}

/// First text frame on `/api/client`.
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Connect {
    Connect { target: String },
}

#[derive(Clone)]
enum SessionTransport {
    Local,
    WebSocket,
    /// Forwarded over this Node's own attach to a gateway.
    Gateway,
    Quic(Connection),
}

impl SessionTransport {
    fn sample_path(&self) -> Value {
        let checked_at_ms = crate::clock::now_ms();
        match self {
            Self::Local => json!({"kind":"local","checked_at_ms":checked_at_ms}),
            Self::WebSocket => json!({"kind":"websocket","checked_at_ms":checked_at_ms}),
            Self::Gateway => json!({"kind":"gateway","checked_at_ms":checked_at_ms}),
            Self::Quic(connection) => json!({
                "kind":"quic",
                "checked_at_ms":checked_at_ms,
                "upstream_device_id":net::device_id(&connection.remote_id()),
                // Iroh selects this endpoint's transmit path. The forwarder's selection can differ.
                "return_path":net::selected_path(connection),
            }),
        }
    }
}

struct Session {
    device_id: String,
    transport: Option<SessionTransport>,
    /// Present only on `/api/local/ws`; it lets a non-member browser use this Node.
    cookie: Option<String>,
    /// Set by `subscribe` to the management permission the device had then.
    subscribed: Option<bool>,
    /// Changes `subscribe` found the client missed, pushed before live ones.
    replay: std::collections::VecDeque<Value>,
    /// The owner at this computer over the owner-only maintenance socket; see `operator_call`.
    operator: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct Principal {
    source: &'static str,
    network_id: String,
    device_id: String,
    epoch: u64,
    can_manage: bool,
}

#[cfg(test)]
#[allow(dead_code)]
struct FrameClient {
    socket: ClientSocket,
    channel: Channel,
}
#[cfg(test)]
#[allow(dead_code)]
impl FrameClient {
    async fn from_socket(
        mut socket: ClientSocket,
        identity: &LocalIdentity,
        target: &str,
    ) -> Result<Self> {
        let channel = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
            let mut handshake = identity.handshake(true, Some(target.to_owned()), PROLOGUE)?;
            send_frame(&mut socket, handshake.write(&[])?).await?;
            let second = next_binary(&mut socket).await?;
            ensure!(
                handshake.read(&second)?.is_empty(),
                "unexpected client handshake payload"
            );
            send_frame(&mut socket, handshake.write(&[])?).await?;
            Ok(handshake.finish()?)
        })
        .await
        .context("client handshake timed out")??;
        Ok(Self { socket, channel })
    }
    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = uuid::Uuid::new_v4().to_string();
        let request = WireRequest {
            id: id.clone(),
            method: method.to_owned(),
            params,
        };
        send_value(&mut self.socket, &mut self.channel, &request).await?;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let value: Value = serde_json::from_slice(
                    &receive_value(&mut self.socket, &mut self.channel).await?,
                )?;
                if value["id"].as_str() != Some(&id) {
                    continue;
                }
                if let Some(error) = value["error"].as_str() {
                    bail!("{error}");
                }
                return Ok(value["result"].clone());
            }
        })
        .await
        .context("client response timed out; outcome may be unknown")?
        .with_context(|| format!("client {method} request failed"))
    }
}

/// Browser sessions this Gateway forwards to other devices. Anyone can open `/api/client`, so
/// `forwarding.sessions` go at once and up to `forwarding.queue` wait, served in arrival order.
pub(crate) struct Forwards {
    slots: Arc<tokio::sync::Semaphore>,
    /// Tickets of the waiting sessions, oldest first: a ticket's index is its place in line.
    waiting: std::sync::Mutex<VecDeque<u64>>,
    tickets: AtomicU64,
}

impl Forwards {
    pub(crate) fn new(forwarding: &crate::config::Forwarding) -> Self {
        Self {
            slots: Arc::new(tokio::sync::Semaphore::new(forwarding.sessions)),
            waiting: Default::default(),
            tickets: AtomicU64::new(0),
        }
    }

    fn position(&self, ticket: u64) -> usize {
        let waiting = self.waiting.lock().expect("forwarding queue");
        waiting
            .iter()
            .position(|held| *held == ticket)
            .map_or(0, |index| index + 1)
    }
}

/// A waiting session's place in line, given up however its wait ends.
struct InLine<'a>(&'a Forwards, u64);
impl Drop for InLine<'_> {
    fn drop(&mut self) {
        let mut waiting = self.0.waiting.lock().expect("forwarding queue");
        waiting.retain(|held| *held != self.1);
    }
}

/// `/api/client`: read the connect frame, then end Noise here when the target is this Node,
/// or relay the ciphertext to the target over `vibeface/client/1`.
pub async fn serve_gateway(node: Arc<Runtime>, mut socket: ClientSocket) -> Result<()> {
    let frame = tokio::time::timeout(HANDSHAKE_TIMEOUT, socket.next())
        .await
        .context("connect frame timed out")?
        .context("client disconnected")??;
    let Message::Text(text) = frame else {
        bail!("the first client frame must be a connect request")
    };
    let Connect::Connect { target } =
        serde_json::from_str(&text).context("invalid connect frame")?;
    if target == node.identity.device_id()? {
        return serve_session(node, socket, None, SessionTransport::WebSocket).await;
    }
    // A public node forwards to any device it can reach; other Nodes only to their own
    // network's Nodes, checked before the session would wait in line.
    if !node.config.forwarding.any {
        let member = async {
            let network = node.membership_state().await?.genesis.network_id;
            {
                let network = network.clone();
                let target = target.clone();
                node.store
                    .call("gateway_authorize", move |store| {
                        store.authorize_node(&network, &target)
                    })
                    .await
            }
        };
        if let Err(error) = member.await {
            return refuse(&mut socket, "target_not_member", error).await;
        }
    }
    let (_slot, early) = forward_slot(&node, &mut socket).await?;
    let mut forwarded = match open_forward(&node, &target).await {
        Ok(forwarded) => forwarded,
        Err(error) => return refuse(&mut socket, "target_unreachable", error).await,
    };
    for frame in early {
        forwarded.send(frame).await?;
    }
    relay_frames(socket, forwarded, node.config.forwarding.rate).await
}

/// Tells the browser why the Gateway ends its session.
async fn refuse<T>(socket: &mut ClientSocket, code: &str, error: anyhow::Error) -> Result<T> {
    let refusal = json!({"type":"error","code":code,"error":format!("{error:#}")});
    let _ = socket.send(Message::Text(refusal.to_string().into())).await;
    Err(error.context("client target refused"))
}

/// A forwarding slot, after waiting in line while all are taken. A waiting browser hears
/// `{"type":"queued","position":n}` every `QUEUE_NOTICE` and position 0 when its turn comes;
/// what it sends meanwhile is kept for the target.
async fn forward_slot(
    node: &Runtime,
    socket: &mut ClientSocket,
) -> Result<(tokio::sync::OwnedSemaphorePermit, Vec<Message>)> {
    let forwards = &node.forwards;
    if let Ok(slot) = forwards.slots.clone().try_acquire_owned() {
        return Ok((slot, Vec::new()));
    }
    let ticket = forwards.tickets.fetch_add(1, Ordering::Relaxed);
    let joined = {
        let mut waiting = forwards.waiting.lock().expect("forwarding queue");
        let room = waiting.len() < node.config.forwarding.queue;
        if room {
            waiting.push_back(ticket);
        }
        room
    };
    if !joined {
        let error = anyhow!("this Gateway relays too many sessions");
        return refuse(socket, "gateway_busy", error).await;
    }
    let _line = InLine(forwards, ticket);
    let queued = |position: usize| {
        Message::Text(
            json!({"type":"queued","position":position})
                .to_string()
                .into(),
        )
    };
    let slot = forwards.slots.clone().acquire_owned();
    tokio::pin!(slot);
    let mut notice = tokio::time::interval(QUEUE_NOTICE);
    let mut early = Vec::new();
    loop {
        tokio::select! {
            slot = &mut slot => {
                let slot = slot?;
                socket.send(queued(0)).await?;
                return Ok((slot, early));
            }
            _ = notice.tick() => socket.send(queued(forwards.position(ticket))).await?,
            frame = socket.next() => match frame {
                Some(Ok(Message::Close(_))) | None => bail!("the client left the queue"),
                Some(frame) => {
                    early.push(frame?);
                    ensure!(early.len() <= QUEUED_FRAMES, "the client sent too much while queued");
                }
            },
        }
    }
}

async fn open_forward(node: &Runtime, target: &str) -> Result<ClientSocket> {
    if node.gateway_hub.is_attached(target)
        && let Ok(stream) = node.gateway_hub.open_client(target).await
    {
        return Ok(ClientSocket::Gateway(Box::new(stream)));
    }
    let opened = async {
        let net = node.net()?;
        let connection = net.connect(target, net::CLIENT).await?;
        let (send, recv) = match connection.open_bi().await {
            Ok(streams) => streams,
            Err(error) => {
                net.drop_connection(&connection, net::CLIENT, b"target stream failed");
                bail!("target connection closed: {error}");
            }
        };
        Ok::<_, anyhow::Error>(ClientSocket::forwarded(send, recv))
    };
    match tokio::time::timeout(FORWARD_DIAL_TIMEOUT, opened).await {
        Ok(Ok(forwarded)) => Ok(forwarded),
        Ok(Err(error)) => Err(unreachable(error)),
        Err(_) => Err(unreachable(anyhow!("peer did not answer in time"))),
    }
}

fn unreachable(error: anyhow::Error) -> anyhow::Error {
    error.context("the target device is unreachable: no relay in common and no direct path")
}

/// Copies frames both ways without reading them; the Noise session ends at the target. With a
/// `rate`, the session's frames together move at most that many bytes a second.
async fn relay_frames(
    mut client: ClientSocket,
    mut target: ClientSocket,
    rate: Option<NonZeroU32>,
) -> Result<()> {
    let mut pace = rate.map(|rate| Pace::new(rate, Instant::now()));
    loop {
        let (frame, to_target) = tokio::select! {
            frame = tokio::time::timeout(IDLE_TIMEOUT, client.next()) => match frame {
                Err(_) => return Err(anyhow!("forwarded client read timed out")),
                Ok(frame) => match frame {
                Some(Ok(Message::Close(_))) | None => return Ok(()),
                Some(frame) => (frame?, true),
                },
            },
            frame = tokio::time::timeout(IDLE_TIMEOUT, target.next()) => match frame {
                Err(_) => return Err(anyhow!("forwarded target read timed out")),
                Ok(frame) => match frame {
                None => return Ok(()),
                Some(frame) => (frame?, false),
                },
            },
        };
        if let Some(pace) = &mut pace {
            let bytes = match &frame {
                Message::Binary(bytes) | Message::Ping(bytes) | Message::Pong(bytes) => bytes.len(),
                Message::Text(text) => text.as_str().len(),
                Message::Close(_) => 0,
            };
            let wait = pace.delay(bytes, Instant::now());
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
        }
        if to_target {
            tokio::time::timeout(CALL_TIMEOUT, target.send(frame))
                .await
                .context("forwarded client write timed out")??;
        } else {
            tokio::time::timeout(CALL_TIMEOUT, client.send(frame))
                .await
                .context("forwarded client write timed out")??;
        }
    }
}

/// A forwarded session's byte budget. It refills at the rate and holds at most a second's
/// worth, so a session bursts briefly and then moves at the rate.
struct Pace {
    rate: f64,
    credit: f64,
    at: Instant,
}

impl Pace {
    fn new(rate: NonZeroU32, now: Instant) -> Self {
        let rate = f64::from(rate.get());
        Self {
            rate,
            credit: rate,
            at: now,
        }
    }

    /// How long to hold the next `bytes` back.
    fn delay(&mut self, bytes: usize, now: Instant) -> Duration {
        let refill = now.saturating_duration_since(self.at).as_secs_f64() * self.rate;
        self.credit = (self.credit + refill).min(self.rate) - bytes as f64;
        self.at = now;
        Duration::from_secs_f64((-self.credit / self.rate).max(0.0))
    }
}

/// The target side of `vibeface/client/1`: each stream is one forwarded client session.
/// Serves a `/api/client` session relayed over the outbound gateway attach WebSocket.
pub(crate) async fn serve_gateway_socket(
    node: Arc<Runtime>,
    stream: crate::net::gateway::GatewayClientStream,
) -> Result<()> {
    let Some(permit) = try_forwarded_slot(&CLIENT_SOCKETS, LOCAL_CLIENT_RESERVE) else {
        bail!("too many forwarded client sessions");
    };
    let res = serve_session(
        node,
        ClientSocket::Gateway(Box::new(stream)),
        None,
        SessionTransport::Gateway,
    )
    .await;
    drop(permit);
    res
}

pub async fn serve_forwarded(node: Arc<Runtime>, connection: Connection) -> Result<()> {
    while let Ok((mut send, recv)) = connection.accept_bi().await {
        let Some(permit) = try_forwarded_slot(&CLIENT_SOCKETS, LOCAL_CLIENT_RESERVE) else {
            let _ = send.reset(0u32.into());
            continue;
        };
        let node = node.clone();
        let transport = SessionTransport::Quic(connection.clone());
        tokio::spawn(async move {
            if let Err(error) =
                serve_session(node, ClientSocket::forwarded(send, recv), None, transport).await
            {
                tracing::debug!(%error, "forwarded client session closed");
            }
            drop(permit);
        });
    }
    Ok(())
}

fn decode_join_request(request: Value) -> Result<ClientCommand> {
    let name = ClientName::decode(text(&request, "method")?);
    ensure!(
        matches!(
            &name,
            Ok(ClientName::JoinCheck
                | ClientName::Join
                | ClientName::JoinStatus
                | ClientName::JoinWithdraw)
        ) && request["params"].is_object(),
        "a join connection only joins"
    );
    match name {
        Ok(name) => Ok(name.assemble(Params::new(request["params"].clone())?)),
        Err(_) => bail!("a join connection only joins"),
    }
}

/// Maximum byte size of an unauthenticated `vibeface/join/1` request frame.
const JOIN_MAX_REQUEST_BYTES: usize = 64 * 1024;
/// Per-stream timeout for unauthenticated `vibeface/join/1` requests.
const JOIN_STREAM_TIMEOUT: Duration = Duration::from_secs(15);
const JOIN_MAX_CONCURRENT_STREAMS: usize = 32;
const JOIN_MAX_PEER_STREAMS: usize = 4;

pub(crate) struct JoinLimits {
    open: Arc<tokio::sync::Semaphore>,
    peers: net::PeerQuotas<JOIN_MAX_PEER_STREAMS>,
}

impl Default for JoinLimits {
    fn default() -> Self {
        Self {
            open: Arc::new(tokio::sync::Semaphore::new(JOIN_MAX_CONCURRENT_STREAMS)),
            peers: Default::default(),
        }
    }
}

/// `vibeface/join/1` admits join_check, join, join_status and join_withdraw.
/// QUIC proves the caller's key, so the session's device is the connection's remote ID.
pub async fn serve_join(node: Arc<Runtime>, connection: Connection, remote: String) -> Result<()> {
    let peer = node.join_limits.peers.for_peer(connection.remote_id());
    let limit = (
        node.join_limits.open.clone(),
        peer.slots.clone(),
        JOIN_STREAM_TIMEOUT,
    );
    net::serve_streams_within(
        connection,
        Some(limit),
        JOIN_MAX_REQUEST_BYTES,
        move |request: Value| {
            let (node, remote) = (node.clone(), remote.clone());
            async move {
                let result = answer_join(&node, &remote, request).await?;
                Ok(json!({"result":result}))
            }
        },
    )
    .await;
    Ok(())
}

/// One `vibeface/join/1` request, over QUIC or the gateway, from the device whose key the
/// transport proved.
pub(crate) async fn answer_join(
    node: &Arc<Runtime>,
    remote: &str,
    request: Value,
) -> Result<Value> {
    let command = decode_join_request(request)?;
    let mut session = Session {
        device_id: remote.to_owned(),
        transport: None,
        cookie: None,
        subscribed: None,
        replay: Default::default(),
        operator: false,
    };
    dispatch(node, &mut session, Ok(command)).await
}

pub async fn serve_local(node: Arc<Runtime>, socket: ClientSocket, cookie: String) -> Result<()> {
    serve_session(node, socket, Some(cookie), SessionTransport::Local).await
}

async fn serve_session(
    node: Arc<Runtime>,
    socket: ClientSocket,
    cookie: Option<String>,
    transport: SessionTransport,
) -> Result<()> {
    serve_session_with_heartbeat(node, socket, cookie, transport, HEARTBEAT).await
}

async fn serve_session_with_heartbeat(
    node: Arc<Runtime>,
    mut socket: ClientSocket,
    cookie: Option<String>,
    transport: SessionTransport,
    heartbeat_period: Duration,
) -> Result<()> {
    let mut local_changes = node.local_access.subscribe();
    let (mut channel, device_id) = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
        let mut handshake = node.identity.handshake(false, None, PROLOGUE)?;
        ensure!(
            handshake.read(&next_binary(&mut socket).await?)?.is_empty(),
            "unexpected first client payload"
        );
        send_frame(&mut socket, handshake.write(&[])?).await?;
        ensure!(
            handshake.read(&next_binary(&mut socket).await?)?.is_empty(),
            "unexpected final client payload"
        );
        let device_id = handshake.remote_id().context("client identity missing")?;
        Ok::<_, anyhow::Error>((handshake.finish()?, device_id))
    })
    .await
    .context("client handshake timed out")??;
    let mut session = Session {
        device_id,
        transport: Some(transport),
        cookie,
        subscribed: None,
        replay: Default::default(),
        operator: false,
    };
    let authority = Authority::initialize(&node, &session, local_changes.clone()).await?;
    let opened = Instant::now();
    let mut guest = if session.cookie.is_none() && authority.principal(&node, &session).is_err() {
        Some(
            GUESTS
                .try_acquire()
                .map_err(|_| anyhow!("too many devices are joining this Node; try again later"))?,
        )
    } else {
        None
    };
    let mut membership = node.membership.subscribe();
    let mut events = node.events.subscribe();
    let mut heartbeat = tokio::time::interval(heartbeat_period);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut received = Instant::now();
    let mut partial_started: Option<Instant> = None;
    let mut calls = Calls::default();
    let mut pushes = Pushes::default();
    let mut resync_pending = false;
    loop {
        calls.start_ordered(&node, &session, &authority);
        let mut delivered = false;
        if authority.ready(&node)? {
            if resync_pending
                && session.subscribed.is_some()
                && pushes.is_empty()
                && let Some(principal) = authority.current(&node, &session)?
            {
                let payload = resync(&node, &principal.network_id);
                pushes.start(&node, &session, principal, payload);
                resync_pending = false;
                session.replay.clear();
            }
            if session.subscribed.is_some()
                && pushes.is_empty()
                && !session.replay.is_empty()
                && let Some(principal) = authority.current(&node, &session)?
                && let Some(payload) = session.replay.pop_front()
            {
                pushes.start(&node, &session, principal, payload);
            }
            if let Some(completed) = calls.take_deferred()
                && let Some(response) = calls.deliver(&node, &mut session, &authority, completed)?
            {
                send_value(&mut socket, &mut channel, &response).await?;
                received = Instant::now();
                delivered = true;
            }
            if let Some(prepared) = pushes.take_deferred()
                && let Some(push) = pushes.deliver(&node, &session, &authority, prepared)?
            {
                send_value(&mut socket, &mut channel, &push).await?;
                delivered = true;
            }
        }
        if delivered {
            continue;
        }
        tokio::select! {
            frame = socket.next() => {
                received = Instant::now();
                match frame.context("client disconnected")?? {
                    Message::Binary(bytes) => {
                        if let Some(plaintext) = channel.open_record(&bytes)? {
                            partial_started = None;
                            let request = serde_json::from_slice::<WireRequest>(&plaintext)
                                .context("invalid client request")
                                .and_then(WireRequest::decode);
                            let response = match request {
                                Ok(request) => calls.accept(&node, &session, &authority, request)?,
                                Err(error) => {
                                    let response = undecodable_request(&plaintext, &error).ok_or(error)?;
                                    calls.reserve(&response.id)?;
                                    Some(response)
                                }
                            };
                            if let Some(response) = response {
                                send_value(&mut socket, &mut channel, &response).await?;
                            }
                        } else { partial_started.get_or_insert_with(Instant::now); }
                    }
                    Message::Ping(_) | Message::Pong(_) => {},
                    _ => bail!("client channel accepts only encrypted binary frames"),
                }
            }
            completed = calls.next(), if calls.running() => {
                if let Some(response) = calls.deliver(&node, &mut session, &authority, completed?)? {
                    send_value(&mut socket, &mut channel, &response).await?;
                    received = Instant::now();
                }
            }
            prepared = pushes.next(), if pushes.running() => {
                if let Some(push) = pushes.deliver(&node, &session, &authority, prepared?)? {
                    send_value(&mut socket, &mut channel, &push).await?;
                }
            }
            event = events.recv(), if session.subscribed.is_some() && session.replay.is_empty() && pushes.is_empty() && authority.ready(&node)? => {
                let Some(principal) = authority.current(&node, &session)? else {
                    resync_pending = true;
                    continue;
                };
                match event {
                    Ok(event) if event.network_id == principal.network_id => {
                        // A burst, such as a sync catching up, is cheaper as one full read than as records per event.
                        let payload = if events.len() > PUSH_BURST {
                            while events.try_recv().is_ok() {}
                            resync(&node, &principal.network_id)
                        } else {
                            event.payload
                        };
                        pushes.start(&node, &session, principal, payload);
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => send_value(&mut socket, &mut channel, &json!({"type":"changed","payload":resync(&node, &principal.network_id)})).await?,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return Ok(()),
                    _ => {},
                }
            }
            _ = heartbeat.tick() => {
                // A live call may legitimately outlast the idle interval. Completion starts a
                // fresh interval, but a half-sent encrypted message still has its own deadline.
                let idle_timeout = if session.subscribed.is_some() { SUBSCRIBED_IDLE_TIMEOUT } else { IDLE_TIMEOUT };
                ensure!(!calls.is_empty() || received.elapsed() < idle_timeout, "client channel idle");
                ensure!(partial_started.is_none_or(|at| at.elapsed() < IDLE_TIMEOUT), "client fragmented message timed out");
                if session.subscribed.is_some() { authority.current(&node, &session)?; }
                if guest.is_some() {
                    if authority.principal(&node, &session).is_ok() { guest = None; }
                    else { ensure!(opened.elapsed() < GUEST_LIFETIME, "a device that is not a member may stay connected for 15 minutes"); }
                }
                tokio::time::timeout(HANDSHAKE_TIMEOUT, socket.send(Message::Ping(Vec::new().into()))).await.context("client heartbeat send timed out")??;
            }
            changed = membership.changed() => {
                changed.context("membership state closed")?;
                calls.check_authority(&node, &session, &authority)?;
                // A removed device loses its subscription at once, not at the next heartbeat; one
                // whose management permission changed reconnects to pick up the new principal.
                if session.subscribed.is_some() {
                    let Some(now) = authority.current(&node, &session)? else { continue; };
                    let now = now.can_manage;
                    ensure!(session.subscribed.is_none_or(|was| was == now), "this device's management permission changed");
                }
            }
            changed = local_changes.changed(), if session.cookie.is_some() => {
                changed.context("local access state closed")?;
                if authority.current(&node, &session).is_err() {
                    bail!("local browser access was revoked");
                }
            }
        }
    }
}

/// A recovery file signed too long ago for this Node to start its wait now.
const RECOVERY_TOO_OLD: &str = "this recovery was signed too long ago; start it again";
/// A veto so close to the recovery's time that some Node may have put it in effect already.
const RECOVERY_DUE: &str = "this recovery is about to take effect and can no longer be stopped";

/// Domain of the recovery root's short-lived permission to read the membership state.
const RECOVERY_READ_DOMAIN: &str = "identity-recovery-read";

async fn dispatch(node: &Arc<Runtime>, session: &mut Session, input: ClientInput) -> Result<Value> {
    // Join requests also come through here from devices not yet in the network; they are not
    // the owner's actions and must not let a stranger fill the log.
    let action = session.operator.then(|| UserAction::of(&input)).flatten();
    let result = if command::client_policy(&input).consistency == ReadConsistency::CommittedDisplay
    {
        let authority = Authority::initialize(node, session, node.local_access.subscribe()).await?;
        let principal = authority.display_principal(node, session).await?;
        let result = dispatch_inner(node, session, input, Some(principal.clone())).await;
        authority.check(node, session, &principal)?;
        result
    } else {
        dispatch_inner(node, session, input, None).await
    };
    if let Some(action) = action {
        action.log(session, &result);
    }
    result
}

/// Reads and plumbing outside the Read lane, which `user.action` would otherwise log on every poll.
const NOT_ACTIONS: &[&str] = &[
    "log",
    "logs",
    "subscribe",
    "authenticate",
    "info",
    "conversation",
    "confirm_writable",
    "diagnostics",
    "provider_models",
    "provider_probe",
    "join_check",
    "join_status",
    "recovery_state",
    "node_join_status",
    "node_join_check",
];

/// A write from any client, logged by name only: never its params or message text.
struct UserAction {
    method: &'static str,
    command: Option<String>,
    ticket_id: Option<String>,
    started: std::time::Instant,
}

impl UserAction {
    fn of(input: &ClientInput) -> Option<Self> {
        let started = std::time::Instant::now();
        let Ok(command) = input else {
            return Some(Self {
                method: "unknown",
                command: None,
                ticket_id: None,
                started,
            });
        };
        let business = match command {
            ClientCommand::Rpc(Ok(business)) => Some(business),
            _ => None,
        };
        let method = business.map_or_else(|| command.name().wire_name(), |b| b.wire_name());
        if command.policy().lane == Lane::Read || NOT_ACTIONS.contains(&method) {
            return None;
        }
        let Some(business) = business else {
            return Some(Self {
                method,
                command: None,
                ticket_id: None,
                started,
            });
        };
        let params = business.params().value();
        let field = |value: &Value| value.as_str().map(str::to_owned);
        Some(Self {
            method,
            command: None,
            ticket_id: field(&params["ticket_id"]),
            started,
        })
    }

    fn log(self, session: &Session, result: &Result<Value>) {
        let Self {
            method,
            command,
            ticket_id,
            started,
        } = self;
        let duration_ms = started.elapsed().as_millis() as u64;
        let (device, operator) = (session.device_id.as_str(), session.operator);
        match result {
            Ok(_) => tracing::info!(
                event = "user.action",
                method,
                command = command.as_deref(),
                ticket_id = ticket_id.as_deref(),
                device,
                operator,
                outcome = "ok",
                duration_ms,
                "user action"
            ),
            Err(error) => {
                let error = format!("{error:#}");
                tracing::warn!(
                    event = "user.action",
                    method,
                    command = command.as_deref(),
                    ticket_id = ticket_id.as_deref(),
                    device,
                    operator,
                    outcome = "error",
                    duration_ms,
                    error,
                    "user action"
                )
            }
        }
    }
}

async fn dispatch_inner(
    node: &Arc<Runtime>,
    session: &mut Session,
    input: ClientInput,
    display_principal: Option<Principal>,
) -> Result<Value> {
    let policy = command::client_policy(&input);
    let display_principal =
        display_principal.filter(|_| policy.consistency == ReadConsistency::CommittedDisplay);
    let _work = match policy.maintenance {
        MaintenancePolicy::Exempt => None,
        MaintenancePolicy::Enter => Some(node.maintenance.enter()?),
    };
    if display_principal.is_none()
        && !policy.guest
        && !local_owner_outside_a_network(node, session).await?
    {
        principal(node, session).await?;
    }
    let command = input
        .map_err(|command::CommandRejection::OuterName| anyhow::anyhow!("unknown client method"))?;
    let provider_probe = matches!(&command, ClientCommand::ProviderProbe(_));
    match command {
        ClientCommand::Info(_params) => {
            let device_id = node.identity.device_id()?;
            let initialized = node.has_membership().await?;
            let mut info = json!({"initialized":initialized,"network_id":null,"device_id":device_id,
                "name":crate::config::UNNAMED_NODE,"version":env!("CARGO_PKG_VERSION")});
            if initialized && principal(node, session).await.is_ok() {
                let state = node.membership_state().await?;
                if let Some(member) = state
                    .project()?
                    .members
                    .iter()
                    .find(|m| m.device_id == device_id)
                {
                    info["name"] = json!(member.name);
                }
                info["network_id"] = json!(state.genesis.network_id);
                info["connection_entry"] = connection_entry(node).await?;
            }
            Ok(info)
        }
        ClientCommand::Authenticate(params) => {
            let params = params.into_value();
            let authenticated = authentication(node, session).await?;
            if let Some(network) = params
                .get("network_id")
                .filter(|value| value.as_str().is_some_and(|text| !text.is_empty()))
                && authenticated.get("network_id").is_some()
                && authenticated["network_id"] != *network
            {
                bail!("client requested another personal network");
            }
            Ok(authenticated)
        }
        ClientCommand::Directory(_params) => {
            let state = node.membership_state().await?;
            let now = crate::clock::now_ms();
            let view = state.project_at(now as u64)?;
            let since = node.recovery_since_ms(&view.recovery_key).await?;
            Ok(json!({"view":view,"state":state,"recovery_since_ms":since,"now_ms":now}))
        }
        ClientCommand::WriteState(_params) => {
            let principal = principal(node, session).await?;
            node.write_status(&principal.network_id).await
        }
        ClientCommand::Diagnostics(_params) => {
            node_operator(node, session).await?;
            node.diagnostics().await
        }
        ClientCommand::Log(params) => {
            let params = params.into_value();
            let source = match params.get("source").map(|source| source.as_str()) {
                None | Some(Some("web")) => crate::logging::Source::Web,
                Some(Some("mobile")) => crate::logging::Source::Mobile,
                _ => {
                    return Err(crate::logging::Refused::rejected(
                        "log source is web or mobile",
                    ));
                }
            };
            crate::logging::submit(
                &node.log_intake,
                &session.device_id,
                source,
                &params["records"],
                crate::clock::now_ms(),
            )
        }
        ClientCommand::Logs(params) => {
            let params = params.into_value();
            node_operator(node, session).await?;
            let filter: crate::logging::Filter =
                serde_json::from_value(params).context("invalid log filter")?;
            let dir = node.data_dir.clone();
            let records =
                tokio::task::spawn_blocking(move || crate::logging::read(&dir, &filter)).await??;
            Ok(json!({"records":records}))
        }
        ClientCommand::ConfirmWritable(_params) => {
            node_operator(node, session).await?;
            let principal = principal(node, session).await?;
            node.confirm_writable()?;
            node.write_status(&principal.network_id).await
        }
        ClientCommand::NodeSettings(_params) => {
            node_operator(node, session).await?;
            node.node_settings().await
        }
        ClientCommand::Delivery(params) => {
            use crate::delivery::types::{ClientAccess, ClientRequest};

            let principal = principal(node, session).await?;
            let request: ClientRequest =
                serde_json::from_value(params.into_value()).context("invalid delivery request")?;
            let access = request.access();
            ensure!(
                matches!(access, ClientAccess::Read)
                    || (principal.source == "membership" && principal.can_manage),
                "delivery writes and spending require a managing member of your personal network"
            );
            if matches!(access, ClientAccess::Writable) {
                ensure!(
                    node.write_status(&principal.network_id).await?["state"] == "writable",
                    "delivery writes wait until this Node is writable"
                );
            }
            node.delivery
                .client_request(node, &principal.network_id, &principal.device_id, request)
                .await
        }
        ClientCommand::ConfigureNode(params) => {
            let params = params.into_value();
            node_operator(node, session).await?;
            let settings = serde_json::from_value(params).context("invalid Node settings")?;
            let cookie = match is_local_only(node, session).await? {
                true => session.cookie.as_deref(),
                false => None,
            };
            node.configure_node(settings, &session.device_id, cookie)
                .await
        }
        ClientCommand::ConfigureProvider(params) => {
            let params = params.into_value();
            node_operator(node, session).await?;
            let change = serde_json::from_value(params).context("invalid provider settings")?;
            let cookie = match is_local_only(node, session).await? {
                true => session.cookie.as_deref(),
                false => None,
            };
            node.configure_provider(change, &session.device_id, cookie)
                .await
        }
        ClientCommand::ProviderModels(params) | ClientCommand::ProviderProbe(params) => {
            let params = params.into_value();
            node_operator(node, session).await?;
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Query {
                provider: crate::providers::Provider,
            }
            let query: Query = serde_json::from_value(params).context("invalid provider query")?;
            if provider_probe {
                Ok(node.refresh_provider_status(query.provider).await)
            } else {
                Ok(json!(node.provider_catalog(query.provider).await))
            }
        }
        ClientCommand::RelaySettings(_params) => {
            node_operator(node, session).await?;
            node.relay_settings()
        }
        ClientCommand::ShareLink(_params) => {
            node_operator(node, session).await?;
            Ok(json!({"link":node.share_link()?.to_string()}))
        }
        ClientCommand::ConfigureRelay(params) => {
            let params = params.into_value();
            node_operator(node, session).await?;
            node.configure_relay(params).await
        }
        ClientCommand::McpTokens(_params) => {
            node_operator(node, session).await?;
            node.mcp_tokens()
        }
        ClientCommand::CreateMcpToken(params) => {
            let params = params.into_value();
            node_operator(node, session).await?;
            node.create_mcp_token(text(&params, "label")?).await
        }
        ClientCommand::RevokeMcpToken(params) => {
            let params = params.into_value();
            node_operator(node, session).await?;
            node.revoke_mcp_token(text(&params, "token_id")?).await
        }
        ClientCommand::CreateMcpApprovalCode(_params) => {
            node_operator(node, session).await?;
            node.create_mcp_approval_code()
        }
        ClientCommand::NodeInvite(_params) => {
            node_operator(node, session).await?;
            node.create_operator_invite().await
        }
        ClientCommand::NodeJoinRequests(_params) => {
            node_operator(node, session).await?;
            node.operator_pending_joins().await
        }
        ClientCommand::Subscribe(params) => {
            let params = params.into_value();
            let principal = principal(node, session).await?;
            session.subscribed = Some(principal.can_manage);
            let vector: std::collections::BTreeMap<String, u64> = {
                let network = principal.network_id.clone();
                node.store
                    .read("subscribe_heads", move |store| store.ticket_heads(&network))
                    .await
            }?
            .into_iter()
            .map(|(author, (seq, _))| (author, seq))
            .collect();
            let behind = params["vector"].as_object().is_some_and(|seen| {
                seen.iter().any(|(author, seq)| {
                    seq.as_u64()
                        .is_some_and(|seq| vector.get(author).is_none_or(|have| *have < seq))
                })
            });
            if behind {
                node.wake_sync_all();
            }
            let notices = node.notices.current(&principal.network_id);
            let replay = match (params["vector"].as_object(), params.get("notices")) {
                (Some(_), Some(seen)) if *seen != notices => Replay::Resync,
                (Some(seen), _)
                    if behind
                        || seen
                            .iter()
                            .any(|(k, v)| v.as_u64() != vector.get(k).copied()) =>
                {
                    Replay::Resync
                }
                _ => Replay::None,
            };
            let kind = replay.kind();
            session.replay = replay.into_pushes(&notices);
            Ok(
                json!({"subscribed":true,"vector":vector,"behind":behind,"replay":kind,"notices":notices}),
            )
        }
        ClientCommand::Rpc(params) => {
            let principal = match display_principal {
                Some(principal) => principal,
                None => principal(node, session).await?,
            };
            let mut params = params;
            bind_client_identity(&mut params, &principal.device_id)?;
            let include_session_path = matches!(&params, Ok(BusinessCommand::Nodes(_)));
            let can_manage_node = principal.can_manage
                || matches!(principal.source, "local_session" | "local_operator");
            let local_cookie = if principal.source == "local_session" {
                session.cookie.clone()
            } else {
                None
            };
            let access = Access::User {
                network_id: principal.network_id,
                scope: crate::runtime::UserScope::Network,
                device_id: principal.device_id,
                can_manage_node,
                local_cookie,
            };
            let mut result = node.rpc(access, params).await?;
            if include_session_path {
                result["session_path"] = session
                    .transport
                    .as_ref()
                    .map_or(Value::Null, SessionTransport::sample_path);
            }
            Ok(result)
        }
        ClientCommand::LocalAccess(params) => {
            let params = params.into_value();
            let _save = node.config_save.lock().await;
            let principal = principal(node, session).await?;
            if let Some(enabled) = params.get("enabled") {
                let enabled = enabled.as_bool().context("enabled must be a boolean")?;
                ensure!(
                    principal.can_manage || (principal.source == "local_session" && !enabled),
                    "only a management client can enable local browser access"
                );
                node.local_access.set_enabled(enabled)?;
            }
            Ok(json!({"enabled":node.local_access.enabled()}))
        }
        ClientCommand::Invite(params) => {
            let params = params.into_value();
            manager_view(node, session).await?;
            let record: InviteRecord = from_field(&params, "record")?;
            let join_id = {
                let device = session.device_id.clone();
                node.store
                    .call("register_invite", move |store| {
                        store.register_invite(&record, &device)
                    })
                    .await
            }?;
            Ok(json!({"join_id":join_id,"entry":node.share_link()?.to_string()}))
        }
        ClientCommand::Entrances(_params) => {
            let _principal = principal(node, session).await?;
            Ok(json!({"entrances":node.entrances().await?,
                "gateways":node.mesh_gateways()}))
        }
        ClientCommand::RelayGrant(params) => {
            let params = params.into_value();
            let principal = principal(node, session).await?;
            ensure!(
                principal.source == "membership",
                "only a member device gets a relay grant"
            );
            node.relay_grant(&principal.device_id, text(&params, "endpoint")?)
                .await
        }
        ClientCommand::JoinCheck(params) => {
            let params = params.into_value();
            let state = {
                let secret = text(&params, "secret")?.to_owned();
                let device = session.device_id.clone();
                node.store
                    .call("invite_state", move |store| {
                        store.invite_state(&secret, &device)
                    })
                    .await
            }?;
            Ok(json!({"invite":state}))
        }
        ClientCommand::Join(params) => {
            let params = params.into_value();
            let join: Join = serde_json::from_value(params).context("invalid join request")?;
            ensure!(
                join.public_key == session.device_id,
                "join key differs from this channel's device"
            );
            let request = {
                let device = session.device_id.clone();
                node.store
                    .call("join", move |store| store.join(&join, &device))
                    .await
            }?;
            node.join_changed(&request.network_id);
            Ok(serde_json::to_value(request)?)
        }
        ClientCommand::JoinStatus(params) => {
            let params = params.into_value();
            let Some(join_id) = params.get("join_id") else {
                manager_view(node, session).await?;
                let pending = serde_json::to_value({
                    let device = session.device_id.clone();
                    node.store
                        .call("pending_joins", move |store| store.pending_joins(&device))
                        .await
                }?)?;
                return Ok(json!({"requests":pending}));
            };
            let join_id = join_id.as_str().context("join_id must be a string")?;
            let reveal = params.get("reveal").and_then(Value::as_str);
            let request = {
                let join_id = join_id.to_owned();
                let device = session.device_id.clone();
                let reveal = reveal.map(str::to_owned);
                node.store
                    .call("join_status", move |store| {
                        store.join_status(&join_id, &device, reveal.as_deref())
                    })
                    .await
            }?;
            if reveal.is_some() {
                node.join_changed(&request.network_id);
            }
            let mut result = serde_json::to_value(&request)?;
            if let Some(admin) = &request.admin_id {
                let view = node.membership_state().await?.project()?;
                if let Ok(member) = view.member(admin) {
                    result["admin_name"] = json!(member.name);
                }
            }
            if request.status == JoinStatus::Joined {
                let state = node.membership_state().await?;
                state.project()?.member(&session.device_id)?;
                result["addresses"] = json!(node.entrances().await?);
                result["state"] = serde_json::to_value(state)?;
            }
            Ok(result)
        }
        ClientCommand::JoinWithdraw(params) => {
            let params = params.into_value();
            let request = {
                let join_id = text(&params, "join_id")?.to_owned();
                let device = session.device_id.clone();
                node.store
                    .call("withdraw_join", move |store| {
                        store.withdraw_join(&join_id, &device)
                    })
                    .await
            }?;
            node.join_changed(&request.network_id);
            Ok(serde_json::to_value(request)?)
        }
        ClientCommand::Approve(params) => {
            let params = params.into_value();
            manager_view(node, session).await?;
            let join_id = text(&params, "join_id")?;
            if {
                let join_id = join_id.to_owned();
                node.store
                    .call("holds_join", move |store| store.holds_join(&join_id))
                    .await
            }? {
                approve_join(node, &session.device_id, &params).await
            } else {
                anyhow::bail!("join request is not held by this Node")
            }
        }
        // A manager revokes any device; any client may revoke itself.
        ClientCommand::Revoke(params) => {
            let params = params.into_value();
            let view = node.membership_state().await?.project()?;
            view.client(&session.device_id)?;
            let event: GovernanceEvent = from_field(&params, "event")?;
            ensure!(
                event.issuer == session.device_id
                    && event.epoch == view.epoch
                    && matches!(event.action, GovernanceAction::Revoke(_)),
                "invalid revoke signer or action"
            );
            view.authorize(&session.device_id, &event.action)?;
            let mut state = node.membership_state().await?;
            state.append(event)?;
            ensure!(
                state.project()?.members.iter().any(|m| m.manage),
                LAST_MANAGER
            );
            node.install_membership(state.clone()).await?;
            authentication(node, session).await
        }
        ClientCommand::Grant(params) => {
            let params = params.into_value();
            let view = manager_view(node, session).await?;
            let event: GovernanceEvent = from_field(&params, "event")?;
            let GovernanceAction::Grant { member } = &event.action else {
                bail!("invalid grant signer or action")
            };
            ensure!(
                event.issuer == session.device_id && event.epoch == view.epoch,
                "invalid grant signer or action"
            );
            // New devices join through `approve`; this only renames a current device or changes
            // a client's permission.
            ensure!(
                view.member(&member.device_id)
                    .is_ok_and(|current| current.kind == member.kind),
                "device is not a member of this personal network"
            );
            view.authorize(&session.device_id, &event.action)?;
            let mut state = node.membership_state().await?;
            state.append(event)?;
            ensure!(
                state.project()?.members.iter().any(|m| m.manage),
                LAST_MANAGER
            );
            node.install_membership(state).await?;
            authentication(node, session).await
        }
        ClientCommand::Veto(params) => {
            let params = params.into_value();
            let view = manager_view(node, session).await?;
            let event: GovernanceEvent = from_field(&params, "event")?;
            let GovernanceAction::Veto { checkpoint, at_ms } = &event.action else {
                bail!("invalid veto signer or action")
            };
            ensure!(
                event.issuer == session.device_id && event.epoch == view.epoch,
                "invalid veto signer or action"
            );
            let mut state = node.membership_state().await?;
            // A retry after the veto landed finds nothing waiting, and changes nothing.
            if !state.events.contains(&event) {
                let now = crate::clock::now_ms_u64();
                ensure!(
                    at_ms.abs_diff(now) <= RECOVERY_SKEW_MS,
                    "this device's clock is too far from this Node's clock"
                );
                let pending = view
                    .pending
                    .as_ref()
                    .filter(|pending| pending.checkpoint == *checkpoint)
                    .context(NO_RECOVERY_WAITING)?;
                // A Node whose clock runs a little ahead may have put it in effect already; the
                // veto would roll it back, but this leaves it time to arrive before that happens.
                ensure!(
                    now + RECOVERY_SKEW_MS < pending.effective_at_ms,
                    RECOVERY_DUE
                );
                let checkpoint = checkpoint.clone();
                state.append(event)?;
                ensure!(
                    state.project_at(now)?.stopped.contains(&checkpoint),
                    NO_RECOVERY_WAITING
                );
                node.install_membership(state).await?;
            }
            authentication(node, session).await
        }
        ClientCommand::ApproveRecovery(params) => {
            let params = params.into_value();
            let view = manager_view(node, session).await?;
            let event: GovernanceEvent = from_field(&params, "event")?;
            let GovernanceAction::Approve { checkpoint, at_ms } = &event.action else {
                bail!("invalid recovery approval signer or action")
            };
            ensure!(
                event.issuer == session.device_id,
                "invalid recovery approval signer or action"
            );
            let mut state = node.membership_state().await?;
            // A retry after the approval landed finds the event and changes nothing.
            if !state.events.contains(&event) {
                ensure!(
                    event.epoch == view.epoch,
                    "invalid recovery approval signer or action"
                );
                let now = crate::clock::now_ms_u64();
                ensure!(
                    *at_ms <= now && now - *at_ms <= RECOVERY_SKEW_MS,
                    "this device's clock is too far from this Node's clock"
                );
                let pending = view
                    .pending
                    .as_ref()
                    .filter(|pending| pending.checkpoint == *checkpoint)
                    .context(NO_RECOVERY_WAITING)?;
                ensure!(
                    *at_ms < pending.effective_at_ms,
                    "this recovery is already due"
                );
                let checkpoint = checkpoint.clone();
                let epoch = event.epoch;
                state.append(event)?;
                let approved = state.project_at(now)?;
                ensure!(
                    approved.epoch > epoch && !approved.stopped.contains(&checkpoint),
                    "this recovery approval did not take effect"
                );
                node.install_membership(state).await?;
            }
            // The approved directory can remove its signer before the reply is sent.
            let state = node.membership_state().await?;
            let now = crate::clock::now_ms_u64();
            let view = state.project_at(now)?;
            Ok(json!({"state":state,"view":view,"now_ms":now}))
        }
        ClientCommand::RecoveryState(params) => {
            let params = params.into_value();
            // The recovery root may not be a member any more, so it proves itself
            // with a two-minute signature bound to this channel's device. The checkpoints its
            // file carries count too, so a Node that missed the last recovery still knows the key.
            let current = node.membership_state().await?;
            let state = current.merge(&carried(&params, &current)?)?;
            let expires = params["expires_at_ms"]
                .as_i64()
                .context("expires_at_ms must be an integer")?;
            let now = crate::clock::now_ms();
            ensure!(
                expires > now && expires <= now + 120_000,
                "recovery proof expired"
            );
            let payload = format!(
                r#"{{"device_id":"{}","expires_at_ms":{expires},"network_id":"{}"}}"#,
                session.device_id, state.genesis.network_id
            );
            let signature = text(&params, "signature")?;
            let key = state
                .recovery_keys()
                .find(|key| {
                    vibeface_secure::verify(
                        key,
                        RECOVERY_READ_DOMAIN,
                        payload.as_bytes(),
                        signature,
                    )
                    .is_ok()
                })
                .context("recovery key does not own this personal network")?;
            state.check_root(key, now as u64, false)?;
            let heads = {
                let network = state.genesis.network_id.clone();
                node.store
                    .read("heads", move |store| store.ticket_heads(&network))
                    .await
            }?;
            Ok(json!({"state":state,"heads":heads,"now_ms":now}))
        }
        ClientCommand::Recover(params) => {
            let params = params.into_value();
            recover(node, session, &params).await?;
            authentication(node, session).await
        }
        ClientCommand::NodeJoinStatus(_params) => {
            ensure!(
                session.operator,
                "Node join status requires the local operator"
            );
            Ok(serde_json::to_value(terminal_node_join_status(node)?)?)
        }
        ClientCommand::NodeJoinCheck(params) => {
            let params = params.into_value();
            check_link_for_local_owner(node, session, &params).await
        }
        ClientCommand::NodeJoin(params) => {
            let params = params.into_value();
            Ok(serde_json::to_value(
                join_from_local_page(node, &params).await?,
            )?)
        }
        ClientCommand::NodeJoinCancel(params) => {
            let params = params.into_value();
            Ok(serde_json::to_value(cancel_node_join(
                node, session, &params,
            )?)?)
        }
        ClientCommand::Rejoin(_params) => {
            removed_and_local(node, session).await?;
            node.request_rejoin();
            Ok(json!({"restarting":true}))
        }
    }
}

/// A recovery file carries its checkpoint vetoes and their complete signed dependencies.
/// Dependencies establish history, and receive the same authorization projection as any sync.
fn carried(params: &Value, state: &NetworkState) -> Result<NetworkState> {
    let checkpoints: Vec<RootCheckpoint> = optional(params, "checkpoints")?;
    let hashes = checkpoints
        .iter()
        .map(RootCheckpoint::hash)
        .collect::<Result<Vec<_>>>()?;
    let events: Vec<GovernanceEvent> = optional(params, "events")?;
    let mut available = BTreeMap::new();
    for event in state.events.iter().chain(&events) {
        available.insert(event.hash()?, event);
    }
    let mut pending = events.iter().filter(|event| {
        matches!(&event.action, GovernanceAction::Veto { checkpoint, .. } if hashes.contains(checkpoint))
    }).map(GovernanceEvent::hash).collect::<Result<Vec<_>>>()?;
    let mut selected = BTreeSet::new();
    while let Some(hash) = pending.pop() {
        if !selected.insert(hash.clone()) {
            continue;
        }
        let event = available
            .get(&hash)
            .context("missing carried governance dependency")?;
        pending.extend(event.parents.iter().cloned());
    }
    let mut events: Vec<_> = selected
        .into_iter()
        .map(|hash| {
            let event = available[&hash];
            ((event.epoch, hash), event.clone())
        })
        .collect();
    events.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(NetworkState {
        genesis: state.genesis.clone(),
        checkpoints,
        events: events.into_iter().map(|(_, event)| event).collect(),
    })
}

fn optional<T: serde::de::DeserializeOwned + Default>(params: &Value, key: &str) -> Result<T> {
    Ok(params
        .get(key)
        .map(|_| from_field(params, key))
        .transpose()?
        .unwrap_or_default())
}

/// Creates the network on an empty Node, or installs the recovery file's next checkpoint.
///
/// The recovery key's signatures authorize this; a fresh Node also needs its one-time
/// capability. A retry of an installed recovery changes nothing.
async fn recover(node: &Runtime, session: &Session, params: &Value) -> Result<()> {
    let empty = NetworkState::new(from_field(params, "genesis")?)?;
    let now = crate::clock::now_ms_u64();
    let node_id = node.identity.device_id()?;
    if !node.has_membership().await? {
        // An empty Node starts a network of its own, which its one-time capability authorizes,
        // so the file's whole history comes along.
        let mut incoming = NetworkState {
            checkpoints: optional(params, "checkpoints")?,
            events: optional(params, "events")?,
            ..empty
        };
        let next = incoming.checkpoints.pop();
        incoming.project()?;
        if let Some(next) = next {
            fresh(&next, now)?;
            incoming.recover_at(next, now)?;
        }
        stays(&incoming.project_at(now)?, &node_id)?;
        {
            let incoming = incoming.clone();
            let capability = text(params, "capability")?.to_owned();
            let device = session.device_id.clone();
            node.store
                .call("bootstrap_network", move |store| {
                    store.bootstrap_network(incoming, &capability, &device)
                })
                .await
        }?;
        node.install_membership(incoming).await?;
        return Ok(());
    }
    let mut incoming = carried(params, &empty)?;
    let Some(next) = incoming.checkpoints.pop() else {
        return Ok(());
    };
    let current = node.membership_state().await?;
    ensure!(
        incoming.genesis == current.genesis,
        "personal network already initialized"
    );
    // Only a checkpoint new here installs anything; a retry changes nothing.
    if current.checkpoints.contains(&next) {
        return Ok(());
    }
    // The vetoes rest on this Node's own history, so they are checked merged into it.
    let mut state = current.merge(&incoming)?;
    // Older checkpoints this Node never saw pass unchecked only as history that was stopped: one
    // that would take effect here is checked like the new one, or a recovery dated back would
    // skip the wait.
    let stopped = state.project_at(now)?.stopped;
    for checkpoint in &incoming.checkpoints {
        if !current.checkpoints.contains(checkpoint) && !stopped.contains(&checkpoint.hash()?) {
            fresh(checkpoint, now)?;
        }
    }
    fresh(&next, now)?;
    state.recover_at(next, now)?;
    stays(&state.project_at(now)?, &node_id)?;
    node.install_membership(state).await?;
    Ok(())
}

/// A new directory takes effect `RECOVERY_DELAY_MS` after its signed time, so that time must be
/// now by this Node's clock. A rotation takes effect at once whatever its time.
fn fresh(checkpoint: &RootCheckpoint, now: u64) -> Result<()> {
    if checkpoint.directory.is_none() {
        return Ok(());
    }
    ensure!(
        checkpoint.issued_at_ms + RECOVERY_SKEW_MS >= now,
        RECOVERY_TOO_OLD
    );
    ensure!(
        checkpoint.issued_at_ms <= now + RECOVERY_SKEW_MS,
        "this device's clock is too far from this Node's clock"
    );
    Ok(())
}

/// This Node must be in the directory a recovery leads to, waiting or not.
fn stays(view: &AuthorizationView, node_id: &str) -> Result<()> {
    let members = view.pending.as_ref().map_or(&view.members, |p| &p.members);
    ensure!(
        members
            .iter()
            .any(|m| m.device_id == node_id && m.kind == IdentityKind::Node),
        "this recovery removes this Node; send it to a Node that stays"
    );
    Ok(())
}

/// One approval step for a join this Node holds; `admin` is the authenticated manager, here or
/// at the entry that forwarded it.
pub(crate) async fn approve_join(
    node: &Arc<Runtime>,
    admin: &str,
    params: &Value,
) -> Result<Value> {
    let join_id = text(params, "join_id")?;
    let request = if params["reject"] == true {
        {
            let join_id = join_id.to_owned();
            let admin = admin.to_owned();
            node.store
                .call("reject_join", move |store| {
                    store.reject_join(&join_id, &admin)
                })
                .await
        }?
    } else if let Some(nonce) = params.get("admin_nonce") {
        let nonce = nonce.as_str().context("admin_nonce must be a string")?;
        {
            let join_id = join_id.to_owned();
            let admin = admin.to_owned();
            let nonce = nonce.to_owned();
            node.store
                .call("approve_nonce", move |store| {
                    store.approve_nonce(&join_id, &admin, &nonce)
                })
                .await
        }?
    } else {
        let event: GovernanceEvent = from_field(params, "event")?;
        let (request, state) = {
            let join_id = join_id.to_owned();
            let admin = admin.to_owned();
            node.store
                .call("approve_grant", move |store| {
                    store.approve_grant(&join_id, &admin, event)
                })
                .await
        }?;
        node.install_membership(state.clone()).await?;
        request
    };
    node.join_changed(&request.network_id);
    Ok(serde_json::to_value(request)?)
}

/// Queued changes past which a session asks its client to re-read instead.
const PUSH_BURST: usize = 32;

/// What a resubscribing client missed while it was away.
#[allow(dead_code)]
enum Replay {
    None,
    Events(Vec<Value>),
    Resync,
}

impl Replay {
    fn kind(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Events(_) => "events",
            Self::Resync => "resync",
        }
    }

    fn into_pushes(self, notices: &Value) -> std::collections::VecDeque<Value> {
        match self {
            Self::None => Default::default(),
            Self::Events(changes) => changes.into(),
            Self::Resync => [json!({"type":"resync","notices":notices})].into(),
        }
    }
}

/// A full re-read covers every change so far, so it carries the current notices.
fn resync(node: &Runtime, network: &str) -> Value {
    json!({"type":"resync","notices":node.notices.current(network)})
}

/// The changes past `seen`, the vector a client already showed, up to `heads`; more than
/// `PUSH_BURST` of them are cheaper as one re-read. An author the client lists nothing of counts
/// from its first event.
/// Linear ticket notifications pass through as-is (clients pull detail/logs on demand).
async fn pushed(_node: &Runtime, _network: &str, _client: &str, payload: Value) -> Value {
    payload
}

/// Reads membership; a member wins over a local cookie.
async fn principal(node: &Runtime, session: &Session) -> Result<Principal> {
    let view = node.membership_state().await?.project()?;
    let node_id = node.identity.device_id()?;
    if let Some(principal) = member_principal(&view, &node_id, session)? {
        return Ok(principal);
    }
    let cookie = session
        .cookie
        .as_deref()
        .context("this device is not a member of the personal network")?;
    view.node(&node_id)?;
    let local = node
        .local_access
        .session(cookie, &node_id, &view.network_id)?;
    ensure!(
        local.device_id == session.device_id,
        "local browser session belongs to another device"
    );
    Ok(Principal {
        source: "local_session",
        network_id: local.network_id,
        device_id: local.device_id,
        epoch: view.epoch,
        can_manage: false,
    })
}

fn member_principal(
    view: &AuthorizationView,
    node_id: &str,
    session: &Session,
) -> Result<Option<Principal>> {
    ensure!(
        view.revocation(node_id).is_none(),
        "this Node has been removed from the personal network"
    );
    if session.operator {
        return Ok(Some(Principal {
            source: "local_operator",
            network_id: view.network_id.clone(),
            device_id: node_id.to_owned(),
            epoch: view.epoch,
            can_manage: false,
        }));
    }
    if let Ok(member) = view.client(&session.device_id) {
        return Ok(Some(Principal {
            source: "membership",
            network_id: view.network_id.clone(),
            device_id: member.device_id,
            epoch: view.epoch,
            can_manage: member.manage,
        }));
    }
    Ok(None)
}

/// Starting over is for the owner at this computer, once the signed removal is installed here.
async fn removed_and_local(node: &Runtime, session: &Session) -> Result<()> {
    let view = node.membership_state().await?.project()?;
    let node_id = node.identity.device_id()?;
    ensure!(
        view.revocation(&node_id).is_some(),
        "this Node has not been removed from the personal network"
    );
    if session.operator {
        return Ok(());
    }
    let cookie = session
        .cookie
        .as_deref()
        .context("only this computer's local page can rejoin")?;
    let local = node
        .local_access
        .session(cookie, &node_id, &view.network_id)?;
    ensure!(
        local.device_id == session.device_id,
        "local browser session belongs to another device"
    );
    Ok(())
}

async fn is_local_only(node: &Runtime, session: &Session) -> Result<bool> {
    Ok(session.cookie.is_some()
        && (!node.has_membership().await?
            || node
                .membership_state()
                .await?
                .project()?
                .client(&session.device_id)
                .is_err()))
}

/// The owner-only maintenance JSON boundary retains policy checks before payload validation.
pub(crate) async fn operator_wire_call(
    node: &Arc<Runtime>,
    method: &str,
    params: Value,
) -> Result<Value> {
    let name = ClientName::decode(method);
    if let Ok(name) = &name {
        let policy = name.policy().operator;
        let method = name.wire_name();
        ensure!(
            policy != OperatorPolicy::Signed
                && !(policy == OperatorPolicy::JoinStatus && params.get("join_id").is_none()),
            "{method} needs the signature of a management client; enroll one with `vibeface client enroll`"
        );
        ensure!(
            policy != OperatorPolicy::Unavailable,
            "{method} is not available from the maintenance socket"
        );
    }
    let input = command::assemble_client(name, Params::new(params)?);
    operator_call(node, input).await
}
async fn operator_call(node: &Arc<Runtime>, input: ClientInput) -> Result<Value> {
    let mut session = Session {
        device_id: node.identity.device_id()?,
        transport: None,
        cookie: None,
        subscribed: None,
        replay: Default::default(),
        operator: true,
    };
    dispatch(node, &mut session, input).await
}

async fn local_owner_outside_a_network(node: &Runtime, session: &Session) -> Result<bool> {
    Ok(session.operator && !node.has_membership().await?)
}

/// A management client, the local page, or the owner at this computer; the owner runs the Node
/// also before it belongs to a personal network, as a public or bootstrap Node does. Methods
/// that act inside a network still ask for its principal.
async fn node_operator(node: &Runtime, session: &Session) -> Result<()> {
    if local_owner_outside_a_network(node, session).await? {
        return Ok(());
    }
    let principal = principal(node, session).await?;
    ensure!(
        principal.can_manage || matches!(principal.source, "local_session" | "local_operator"),
        "management permission or local browser access required"
    );
    Ok(())
}

async fn manager_view(node: &Runtime, session: &Session) -> Result<AuthorizationView> {
    let view = node.membership_state().await?.project()?;
    view.manager(&session.device_id)?;
    Ok(view)
}

/// Members get the directory; anyone else learns only whether this device was revoked, or
/// where the recovery that names it as a manager stands.
async fn authentication(node: &Runtime, session: &Session) -> Result<Value> {
    if !node.has_membership().await? {
        return Ok(json!({"principal":null,"initialized":false,"revoked":false}));
    }
    let state = node.membership_state().await?;
    // The browser checks the view against the state at this same time.
    let now = crate::clock::now_ms();
    let view = state.project_at(now as u64)?;
    match principal(node, session).await {
        Ok(principal) => Ok(
            json!({"principal":principal,"network_id":view.network_id,"state":state,"view":view,"recovery_since_ms":node.recovery_since_ms(&view.recovery_key).await?,"local_auto_access":node.local_access.enabled(),"now_ms":now}),
        ),
        // This Node's own browsers get the signed history that removed it, to check themselves.
        Err(_)
            if view.revocation(&node.identity.device_id()?).is_some()
                && (session.cookie.is_some() || view.client(&session.device_id).is_ok()) =>
        {
            Ok(
                json!({"principal":null,"initialized":true,"network_id":view.network_id,"node_revoked":true,"state":state,"now_ms":now}),
            )
        }
        Err(_) => {
            let recovery = recovery_status(&state, &view, &session.device_id)?;
            let owns_recovery = !recovery.is_null();
            let mut result = json!({"principal":null,"initialized":true,"revoked":view.cutoff(&session.device_id).is_some(),"recovery":recovery,"now_ms":now});
            if owns_recovery {
                result["network_id"] = json!(view.network_id);
            }
            Ok(result)
        }
    }
}

fn recovery_status(state: &NetworkState, view: &AuthorizationView, device: &str) -> Result<Value> {
    let manages = |members: &[Member]| members.iter().any(|m| m.device_id == device && m.manage);
    if let Some(pending) = view.pending.as_ref().filter(|p| manages(&p.members)) {
        return Ok(
            json!({"status":"waiting","checkpoint_hash":pending.checkpoint,"effective_at_ms":pending.effective_at_ms}),
        );
    }
    for checkpoint in state.checkpoints.iter().rev() {
        if checkpoint
            .directory
            .as_ref()
            .is_some_and(|d| manages(&d.members))
            && view.stopped.contains(&checkpoint.hash()?)
        {
            return Ok(json!({"status":"stopped","checkpoint_hash":checkpoint.hash()?}));
        }
    }
    Ok(Value::Null)
}

async fn connection_entry(node: &Runtime) -> Result<Value> {
    let url = reqwest::Url::parse(&node.config.public_url)?;
    Ok(json!({"address":url.origin().ascii_serialization(),"device_id":node.identity.device_id()?}))
}

fn bind_client_identity(command: &mut BusinessInput, subject: &str) -> Result<()> {
    let params = command::business_params_mut(command);
    let input = params.value();
    if let Some(signer) = input.pointer("/attestation/device_id") {
        ensure!(
            signer.as_str() == Some(subject),
            "the write is signed by another device"
        );
    }
    if let Some(client) = input.get("client_id") {
        ensure!(
            client.as_str() == Some(subject),
            "client_id differs from authenticated client"
        );
    }
    Ok(())
}

/// The ticket in an invite: `vibeface://join/vibeface1…` or `vibeface1…` alone.
pub fn parse_join_link(link: &str) -> Result<Ticket> {
    Ok(Ticket::from_link(link)?)
}

/// Saved so an interrupted join, from the terminal or the local page, resumes with the same
/// commitment.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingJoin {
    link: String,
    name: String,
    nonce: String,
    /// `(network_id, admin_id, admin_nonce)` fixed before this Node reveals its nonce; the short code and the
    /// joined network come from these, never from a later answer of the entry.
    pinned: Option<(String, String, String)>,
}

/// How long QUIC has to itself before the gateway is tried beside it.
const JOIN_QUIC_HEAD_START: Duration = Duration::from_secs(2);
/// How long a join keeps trying to reach its entry over the gateway before a request is sent.
const JOIN_GATEWAY_PATIENCE: Duration = Duration::from_secs(20);

enum JoinLink {
    Direct(Connection),
    Isolated {
        net: Arc<Net>,
        entry: String,
    },
    Gateway {
        node: Arc<Runtime>,
        entry: String,
        _attach: Option<net::gateway::JoinAttach>,
    },
}
impl JoinLink {
    /// A link to the ticket's entry Node over QUIC, or over the gateway when QUIC does not
    /// reach it soon. The choice is made before any request that changes state is sent, and
    /// holds for the whole join.
    async fn open(node: &Arc<Runtime>, ticket: &Ticket) -> Result<Self> {
        let Some(origin) = node
            .config
            .network
            .effective_gateway(node.config.forwarding.any)
        else {
            return Self::open_quic(node, ticket, false).await;
        };
        let quic = Self::open_quic(node, ticket, true);
        let gateway = Self::open_gateway(node, ticket, origin);
        tokio::pin!(quic, gateway);
        let unreachable = |error: anyhow::Error| {
            tracing::debug!(event = "join.gateway_unreachable", %error);
        };
        match tokio::time::timeout(JOIN_QUIC_HEAD_START, &mut quic).await {
            Ok(Ok(link)) => return Ok(link),
            Ok(Err(error)) => {
                return gateway.await.map_err(|other| {
                    unreachable(other);
                    error
                });
            }
            Err(_) => {}
        }
        tokio::select! {
            biased;
            result = &mut quic => match result {
                Ok(link) => Ok(link),
                Err(error) => gateway.await.map_err(|other| {
                    unreachable(other);
                    error
                }),
            },
            result = &mut gateway => match result {
                Ok(link) => Ok(link),
                Err(other) => {
                    unreachable(other);
                    quic.await
                }
            },
        }
    }

    /// Proves with a read-only `join_check` that the entry answers joins over the gateway.
    async fn open_gateway(node: &Arc<Runtime>, ticket: &Ticket, origin: String) -> Result<Self> {
        let client = &node.gateway_client;
        // A Node that is not running has no attach of its own.
        let attach = node
            .net()
            .is_err()
            .then(|| client.attach_for_join(node.clone(), origin));
        ensure!(
            client.wait_connected(net::DIAL_TIMEOUT).await,
            "gateway not connected"
        );
        let entry = ticket.entry_id();
        let probe = json!({"method":"join_check","params":{"secret":hex::encode(ticket.secret)}});
        let (result, _) = client
            .peer_request(&node.identity, &entry, net::JOIN, &probe, net::DIAL_TIMEOUT)
            .await;
        // A refusal is an answer from the authenticated entry too.
        if let Err(error) = result
            && net::Unanswered::is(&net::after_peer_send(error, |error| {
                net::Unanswered::error(error.to_string())
            }))
        {
            bail!("join entry did not answer over the gateway");
        }
        Ok(Self::Gateway {
            node: node.clone(),
            entry,
            _attach: attach,
        })
    }

    /// A link to the ticket's entry Node, dialed at the addresses and relay the ticket carries
    /// and where the mesh or the configured relays find it.
    async fn open_quic(node: &Runtime, ticket: &Ticket, dial: bool) -> Result<Self> {
        let entry = ticket.entry_id();
        let token = net::relay_token(&ticket.invite_hash());
        let network = &node.config.network;
        let hints = net::link_addr(&ticket.entry).await?;
        let config = NetworkConfig {
            bind: network.bind.map(|address| SocketAddr::new(address.ip(), 0)),
            ..NetworkConfig::default()
        };
        // iroh reads a relay's token only when it first connects, and it connects to a relay in
        // its map on its own once bound, so the relays go in once their tokens are known.
        let isolated = || Net::bind(&node.identity.secret_key_hex, &config, 0, vec![]);
        let mut lookup_endpoint = None;
        let db = node.data_dir.join("mesh.sqlite3");
        // The entry's home relays: where the mesh says it is, and where the ticket says it was.
        let homes = |record: &Option<net::mesh::record::MeshRecord>| -> Vec<iroh::RelayUrl> {
            record
                .as_ref()
                .and_then(|record| record.relay_url.as_deref())
                .and_then(|url| net::relay_url(url).ok())
                .into_iter()
                .chain(hints.relay_urls().cloned())
                .collect()
        };
        let (record, open) = match node.net().ok().and_then(|net| net.mesh()) {
            Some(mesh) => {
                let record = mesh.find(&entry).await;
                let open: Vec<_> = homes(&record)
                    .into_iter()
                    .filter(|url| net::mesh::open_relay(mesh.table().entries(), url))
                    .collect();
                (record, open)
            }
            None if network.mesh.enabled => {
                let link = Arc::new(isolated().await?);
                let record = net::mesh::find_through(&link, &network.mesh, &db, &entry).await;
                lookup_endpoint = Some(link);
                let entries =
                    net::mesh::table::read(&db, &network.mesh.network).unwrap_or_default();
                let open: Vec<_> = homes(&record)
                    .into_iter()
                    .filter(|url| net::mesh::open_relay(&entries, url))
                    .collect();
                (record, open)
            }
            None => (None, vec![]),
        };
        let entry_addr = record
            .as_ref()
            .map(|record| net::mesh::record_addr(record, network.mesh.allow_private))
            .transpose()?;
        // A relay configured with a token keeps it. The entry's home relays, found on the mesh or
        // named by the ticket, get the invite token unless they admit anyone; not found on the
        // mesh, the entry may run any configured relay.
        let mut relays = network
            .relays
            .iter()
            .map(|relay| {
                let credential = relay
                    .token
                    .clone()
                    .or_else(|| record.is_none().then(|| token.clone()));
                Ok((net::relay_url(&relay.url)?, credential))
            })
            .collect::<Result<Vec<_>>>()?;
        let mesh_home = entry_addr.iter().flat_map(|addr| addr.relay_urls()).take(1);
        for home in mesh_home.chain(hints.relay_urls()) {
            let credential = (!open.contains(home)).then(|| token.clone());
            match relays.iter_mut().find(|(known, _)| known == home) {
                Some((_, slot @ None)) => *slot = credential,
                Some(_) => {}
                None => relays.push((home.clone(), credential)),
            }
        }
        ensure!(
            record.is_some() || !relays.is_empty() || hints.ip_addrs().next().is_some(),
            "the invite carries no address of its entry Node, which is not on the mesh, and no relay is configured to reach it"
        );
        let mut addrs: Vec<TransportAddr> = entry_addr
            .map(|addr| addr.addrs.into_iter().collect())
            .unwrap_or_default();
        addrs.extend(hints.ip_addrs().copied().map(TransportAddr::Ip));
        // Direct joins keep the authenticated UDP path for subsequent synchronization.
        // Never add an invitation's relay credentials to the long-lived endpoint.
        if relays.is_empty()
            && let Ok(live) = node.net()
        {
            let addr = EndpointAddr::from_parts(net::endpoint_id(&entry)?, addrs);
            let connection =
                tokio::time::timeout(net::DIAL_TIMEOUT, live.endpoint.connect(addr, net::JOIN))
                    .await
                    .context("join entry did not answer")??;
            return Ok(Self::Direct(connection));
        }
        let link = match lookup_endpoint {
            Some(link) => link,
            None => Arc::new(isolated().await?),
        };
        for (url, credential) in &relays {
            link.insert_relay(url.clone(), credential.clone()).await;
        }
        addrs.extend(relays.into_iter().map(|(url, _)| TransportAddr::Relay(url)));
        link.learn(&EndpointAddr::from_parts(net::endpoint_id(&entry)?, addrs))
            .await;
        if dial {
            link.connect(&entry, net::JOIN)
                .await
                .context("join entry did not answer")?;
        }
        Ok(Self::Isolated { net: link, entry })
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let request = json!({"method":method,"params":params});
        let reply = match self {
            Self::Direct(connection) => {
                tokio::time::timeout(CALL_TIMEOUT, net::call(connection, &request))
                    .await
                    .context("join request timed out")??
            }
            Self::Isolated { net, entry } => {
                net.request(entry, net::JOIN, &request, CALL_TIMEOUT)
                    .await?
            }
            Self::Gateway { node, entry, .. } => {
                let deadline = Instant::now() + JOIN_GATEWAY_PATIENCE;
                loop {
                    node.gateway_client
                        .wait_connected(deadline.saturating_duration_since(Instant::now()))
                        .await;
                    let (result, sent) = node
                        .gateway_client
                        .peer_request(
                            &node.identity,
                            entry,
                            net::JOIN,
                            &request,
                            JOIN_GATEWAY_PATIENCE,
                        )
                        .await;
                    // Only a request that never left is tried again.
                    if sent || Instant::now() >= deadline {
                        return result;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        };
        Ok(reply["result"].clone())
    }

    async fn close(&self) {
        match self {
            Self::Direct(connection) => connection.close(0u32.into(), b"join complete"),
            Self::Isolated { net, .. } => net.close().await,
            Self::Gateway { .. } => {}
        }
    }
}

/// `vibeface join`: this Node asks the ticket's entry to admit it and waits for approval.
pub async fn join_network(dir: &Path, link: &str, name: &str) -> Result<NetworkState> {
    let node = Arc::new(Runtime::open(dir).await?);
    let report = |progress| match progress {
        NodeJoin::Confirming { code, admin } => {
            eprintln!("安全码：{code}。在「{admin}」上比对一致后允许。")
        }
        _ => eprintln!("已提交加入请求，等待管理设备批准。"),
    };
    join_as_node(&node, link, name, report, &tokio::sync::Notify::new()).await
}

/// How far this Node's own join has come; the local page and `vibeface join` show it while the
/// manager approves.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum NodeJoin {
    Waiting,
    Confirming { code: String, admin: String },
    Joined,
    Failed { reason: String },
    Cancelled,
}

/// The local page withdrew this join before the manager approved it.
#[derive(Debug)]
struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("join cancelled")
    }
}
impl std::error::Error for Cancelled {}

/// Who started this Node's join: its local page, by the capability it holds, or `vibeface join`
/// through the maintenance socket only this computer's owner can reach.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum JoinOwner {
    Page(String),
    Terminal,
}

/// The join this Node runs for its own local page or terminal, one at a time.
pub(crate) struct NodeJoinTask {
    link: String,
    owner: JoinOwner,
    status: NodeJoin,
    task: futures_util::future::AbortHandle,
    cancel: Arc<tokio::sync::Notify>,
}

/// Asks the invite's Node whether it would still take this link, before this Node commits to it
/// and before the page asks for a name. The local operator or the page holding the setup
/// capability may ask.
async fn check_link_for_local_owner(
    node: &Arc<Runtime>,
    session: &Session,
    params: &Value,
) -> Result<Value> {
    ensure!(
        !node.has_membership().await?,
        "this Node already belongs to a personal network"
    );
    if !session.operator {
        let capability = text(params, "capability")?.to_owned();
        node.store
            .call("verify_bootstrap_capability", move |store| {
                store.verify_bootstrap_capability(&capability)
            })
            .await?;
    }
    let ticket = parse_join_link(text(params, "link")?)?;
    let link = JoinLink::open(node, &ticket).await?;
    let reply = link
        .call("join_check", json!({"secret":hex::encode(ticket.secret)}))
        .await;
    link.close().await;
    reply
}

async fn join_from_local_page(node: &Arc<Runtime>, params: &Value) -> Result<NodeJoin> {
    let owner = JoinOwner::Page(text(params, "capability")?.to_owned());
    start_node_join(node, text(params, "link")?, text(params, "name")?, owner).await
}

/// Starts, or reports, this fresh Node's join. Asking again with the same link only reads how
/// far it got, so a caller unsure whether its last ask arrived simply asks again. A new link
/// from the same owner replaces an unfinished join; its commitment was never revealed for the
/// new invite. A join someone else started is left alone.
pub(crate) async fn start_node_join(
    node: &Arc<Runtime>,
    link: &str,
    name: &str,
    owner: JoinOwner,
) -> Result<NodeJoin> {
    // Every form of one invite is the same join.
    let link = parse_join_link(link)?.encode()?;
    let name = name.to_owned();
    ensure!(name.chars().count() <= 128, "device name is too long");
    let existing_status = |slot: &mut Option<NodeJoinTask>| -> Result<Option<NodeJoin>> {
        let Some(current) = slot.as_ref() else {
            return Ok(None);
        };
        let ended = matches!(
            current.status,
            NodeJoin::Failed { .. } | NodeJoin::Cancelled
        );
        // An end without joining is reported once; asking again after that starts over.
        if current.link == link && current.owner == owner {
            let status = current.status.clone();
            if ended {
                *slot = None;
            }
            return Ok(Some(status));
        }
        ensure!(
            ended || current.owner == owner,
            "another join is already running on this computer"
        );
        Ok(None)
    };
    {
        let mut slot = node
            .node_join
            .lock()
            .map_err(|_| anyhow!("join state unavailable"))?;
        if let Some(status) = existing_status(&mut slot)? {
            return Ok(status);
        }
    }
    ensure!(
        !node.has_membership().await?,
        "this Node already belongs to a personal network"
    );
    if let JoinOwner::Page(capability) = &owner {
        {
            let capability = capability.clone();
            node.store
                .call("verify_bootstrap_capability", move |store| {
                    store.verify_bootstrap_capability(&capability)
                })
                .await
        }?;
    }
    let mut slot = node
        .node_join
        .lock()
        .map_err(|_| anyhow!("join state unavailable"))?;
    if let Some(status) = existing_status(&mut slot)? {
        return Ok(status);
    }
    if let Some(previous) = slot.take() {
        previous.task.abort();
        let _ = std::fs::remove_file(node.data_dir.join("join.json"));
    }
    // A commitment kept for another link belongs to a join nobody waits on any more.
    forget_join_for_another_link(&node.data_dir, &link)?;
    let runner = node.clone();
    let joining = link.clone();
    let cancel = Arc::new(tokio::sync::Notify::new());
    let cancelled = cancel.clone();
    let (task, registration) = futures_util::future::AbortHandle::new_pair();
    let joining_task = async move {
        let report = |status: NodeJoin| {
            if let Ok(mut slot) = runner.node_join.lock()
                && let Some(current) = slot.as_mut()
                && current.link == joining
            {
                current.status = status;
            }
        };
        match join_as_node(&runner, &joining, &name, &report, &cancelled).await {
            Ok(_) => report(NodeJoin::Joined),
            Err(error) if error.is::<Cancelled>() => {
                let _ = std::fs::remove_file(runner.data_dir.join("join.json"));
                report(NodeJoin::Cancelled);
            }
            Err(error) => {
                tracing::warn!(event = "join.local_failed", %error, "this Node's join failed");
                // The entry may already hold the request, so the commitment stays: asking again
                // with the same link resumes it instead of sending a second one.
                let mut reason = error.to_string();
                reason.truncate(reason.floor_char_boundary(512));
                report(NodeJoin::Failed { reason });
            }
        }
    };
    node.spawn_background(async move {
        let _ = futures_util::future::Abortable::new(joining_task, registration).await;
    })?;
    *slot = Some(NodeJoinTask {
        link,
        owner,
        status: NodeJoin::Waiting,
        task,
        cancel,
    });
    Ok(NodeJoin::Waiting)
}

fn forget_join_for_another_link(dir: &std::path::Path, link: &str) -> Result<()> {
    let path = dir.join("join.json");
    let pending = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<PendingJoin>(&bytes)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if parse_join_link(&pending.link)?.encode()? != link {
        std::fs::remove_file(&path)?;
    }
    Ok(())
}

/// Reads a terminal-owned join without starting, resuming or clearing it.
fn terminal_node_join_status(node: &Runtime) -> Result<NodeJoin> {
    let slot = node
        .node_join
        .lock()
        .map_err(|_| anyhow!("join state unavailable"))?;
    let current = slot
        .as_ref()
        .filter(|current| current.owner == JoinOwner::Terminal)
        .context("no terminal join is running")?;
    Ok(current.status.clone())
}

/// Withdraws the join belonging to the terminal or the page holding its setup capability.
/// Only waiting is cut short: once the manager approved, the join installs and the reply says so.
fn cancel_node_join(node: &Runtime, session: &Session, params: &Value) -> Result<NodeJoin> {
    let owner = if session.operator {
        JoinOwner::Terminal
    } else {
        JoinOwner::Page(text(params, "capability")?.to_owned())
    };
    let slot = node
        .node_join
        .lock()
        .map_err(|_| anyhow!("join state unavailable"))?;
    let current = slot
        .as_ref()
        .filter(|current| current.owner == owner)
        .context("no join owned by this caller is running")?;
    current.cancel.notify_one();
    Ok(current.status.clone())
}

async fn unless_cancelled<T>(
    cancel: &tokio::sync::Notify,
    work: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        result = work => result,
        () = cancel.notified() => Err(Cancelled.into()),
    }
}

/// Joins `node` to the network of the invite, resuming a join this Node already committed to.
async fn join_as_node(
    node: &Arc<Runtime>,
    link: &str,
    name: &str,
    report: impl Fn(NodeJoin),
    cancel: &tokio::sync::Notify,
) -> Result<NetworkState> {
    let ticket = parse_join_link(link)?;
    ensure!(
        !node.has_membership().await?,
        "this Node already belongs to a personal network"
    );
    let path = node.data_dir.join("join.json");
    let mut pending = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<PendingJoin>(&bytes)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => PendingJoin {
            link: link.trim().to_owned(),
            name: name.to_owned(),
            nonce: crate::crypto::random_hex(32),
            pinned: None,
        },
        Err(error) => return Err(error.into()),
    };
    ensure!(
        parse_join_link(&pending.link).is_ok_and(|pending| pending == ticket)
            && pending.name == name,
        "another join is in progress; delete join.json to abandon it"
    );
    crate::config::private_write(&path, &serde_json::to_vec(&pending)?)?;
    let device = node.identity.device_id()?;
    let client = unless_cancelled(cancel, JoinLink::open(node, &ticket)).await?;
    let request: JoinRequest = serde_json::from_value(
        unless_cancelled(
            cancel,
            client.call(
                "join",
                json!({"secret":hex::encode(ticket.secret),"public_key":device,"kind":IdentityKind::Node,"name":name,"commit":join_commit(&device, &pending.nonce)?}),
            ),
        )
        .await?,
    )?;
    let invite = invite_id(&ticket.invite_hash())?;
    ensure!(
        request.invite_id == invite,
        "entry answered for another invite"
    );
    let join_id = request.join_id;
    report(NodeJoin::Waiting);
    let deadline = Instant::now() + Duration::from_secs(11 * 60);
    let approval = async {
        let mut shown = false;
        loop {
            ensure!(
                Instant::now() < deadline,
                "approval timed out; run the same command again to resume"
            );
            let status = client
                .call("join_status", json!({"join_id":join_id}))
                .await?;
            let request: JoinRequest = serde_json::from_value(status.clone())?;
            match request.status {
                JoinStatus::Joined => {
                    let state: NetworkState = from_field(&status, "state")?;
                    ensure!(
                        pending.pinned.as_ref().map(|pin| pin.0.as_str())
                            == Some(request.network_id.as_str())
                            && state.genesis.network_id == request.network_id,
                        "entry returned another personal network"
                    );
                    let view = state.project()?;
                    view.node(&device)?;
                    view.node(&ticket.entry_id())?;
                    let addresses: Vec<net::SignedAddress> = from_field(&status, "addresses")?;
                    client.close().await;
                    node.store_membership(state.clone()).await?;
                    node.merge_addresses(&request.network_id, addresses).await?;
                    node.wake_sync_all();
                    let _ = std::fs::remove_file(&path);
                    return anyhow::Ok(state);
                }
                JoinStatus::Rejected | JoinStatus::Withdrawn | JoinStatus::Expired => {
                    let _ = std::fs::remove_file(&path);
                    bail!(
                        "join request {:?}: {}",
                        request.status,
                        request.reason.as_deref().unwrap_or("expired")
                    );
                }
                JoinStatus::Confirming if !shown => {
                    let seen = (
                        request.network_id,
                        request.admin_id.context("entry omitted the manager")?,
                        request
                            .admin_nonce
                            .context("entry omitted the manager nonce")?,
                    );
                    if pending.pinned.is_none() {
                        pending.pinned = Some(seen.clone());
                        crate::config::private_write(&path, &serde_json::to_vec(&pending)?)?;
                    }
                    let (network, admin, admin_nonce) =
                        pending.pinned.as_ref().context("pinned")?;
                    ensure!(
                        *network == seen.0 && *admin == seen.1 && *admin_nonce == seen.2,
                        "the entry changed the join after the short code was fixed; delete join.json and ask for a new link"
                    );
                    let code = short_code(
                        network,
                        &invite,
                        &device,
                        admin,
                        admin_nonce,
                        &pending.nonce,
                    )?;
                    let admin = status["admin_name"]
                        .as_str()
                        .unwrap_or("管理设备")
                        .to_owned();
                    report(NodeJoin::Confirming { code, admin });
                    client
                        .call(
                            "join_status",
                            json!({"join_id":join_id,"reveal":pending.nonce}),
                        )
                        .await?;
                    shown = true;
                }
                _ => tokio::time::sleep(Duration::from_secs(2)).await,
            }
        }
    };
    tokio::pin!(approval);
    tokio::select! {
        result = &mut approval => result,
        () = cancel.notified() => {
            // Withdrawn at the entry, the request leaves every manager's list; one approved
            // first still completes here.
            let reply = client.call("join_withdraw", json!({"join_id":join_id})).await?;
            let request: JoinRequest = serde_json::from_value(reply)?;
            match request.status {
                JoinStatus::Joined => approval.await,
                _ => Err(Cancelled.into()),
            }
        }
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    let text = value[key]
        .as_str()
        .with_context(|| format!("{key} is required"))?;
    ensure!(
        !text.is_empty() && text.len() <= 2048 && !text.chars().any(char::is_control),
        "invalid {key}"
    );
    Ok(text)
}
fn from_field<T: serde::de::DeserializeOwned>(value: &Value, key: &str) -> Result<T> {
    serde_json::from_value(
        value
            .get(key)
            .cloned()
            .with_context(|| format!("{key} is required"))?,
    )
    .with_context(|| format!("invalid {key}"))
}
/// The answer to a request that does not decode, such as params with a lone surrogate, so only
/// that request fails and the channel stays; `None` when it has no valid ID to answer. A `log`
/// batch gets `log_rejected`, so the sender drops it instead of sending it again.
fn undecodable_request(plaintext: &[u8], error: &anyhow::Error) -> Option<Response> {
    #[derive(Deserialize)]
    struct Envelope {
        id: String,
        #[serde(default)]
        method: Option<Value>,
    }
    let envelope: Envelope = serde_json::from_slice(plaintext).ok()?;
    valid_business_id(&envelope.id).then(|| Response {
        id: envelope.id,
        result: Value::Null,
        error: Some(format!("{error:#}")),
        code: Some(if envelope.method == Some(json!("log")) {
            crate::logging::Refused::REJECTED
        } else {
            "invalid_request"
        }),
    })
}
fn validate_request(request: &WireRequest) -> Result<()> {
    ensure!(valid_business_id(&request.id), "invalid request ID");
    ensure!(
        !request.method.is_empty() && request.method.len() <= 64 && request.params.is_object(),
        "invalid client method or params"
    );
    Ok(())
}
async fn send_frame(socket: &mut ClientSocket, record: Vec<u8>) -> Result<()> {
    tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        socket.send(Message::Binary(record.into())),
    )
    .await
    .context("client send timed out")?
}
async fn next_binary(socket: &mut ClientSocket) -> Result<Vec<u8>> {
    while let Some(frame) = socket.next().await {
        match frame? {
            Message::Binary(bytes) => {
                ensure!(bytes.len() <= 65_535, "client frame too large");
                return Ok(bytes.to_vec());
            }
            // A Gateway tells a client waiting for a forwarding slot its place in line.
            Message::Text(text)
                if serde_json::from_str::<Value>(&text).is_ok_and(|v| v["type"] == "queued") => {}
            Message::Text(text) => bail!("Gateway refused the connection: {text}"),
            Message::Ping(_) | Message::Pong(_) => {}
            _ => bail!("client channel accepts only encrypted binary frames"),
        }
    }
    bail!("client disconnected")
}
async fn send_value<T: Serialize>(
    socket: &mut ClientSocket,
    channel: &mut Channel,
    value: &T,
) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    for record in channel.seal_message(&bytes)? {
        send_frame(socket, record).await?;
    }
    Ok(())
}
#[cfg(test)]
#[allow(dead_code)]
async fn receive_value(socket: &mut ClientSocket, channel: &mut Channel) -> Result<Vec<u8>> {
    loop {
        if let Some(value) = channel.open_record(&next_binary(socket).await?)? {
            return Ok(value);
        }
    }
}
