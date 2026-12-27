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
mod snapshot;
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
    Quic(Connection),
}

impl SessionTransport {
    fn sample_path(&self) -> Value {
        let checked_at_ms = crate::clock::now_ms();
        match self {
            Self::Local => json!({"kind":"local","checked_at_ms":checked_at_ms}),
            Self::WebSocket => json!({"kind":"websocket","checked_at_ms":checked_at_ms}),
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
    observation: Option<crate::runtime::ObservationGuard>,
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
struct FrameClient {
    socket: ClientSocket,
    channel: Channel,
}
#[cfg(test)]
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
    if node.gateway_hub.is_attached(target) {
        if let Ok(stream) = node.gateway_hub.open_client(target).await {
            return Ok(ClientSocket::Gateway(Box::new(stream)));
        }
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
        SessionTransport::WebSocket,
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
                let command = decode_join_request(request)?;
                let mut session = Session {
                    device_id: remote,
                    transport: None,
                    cookie: None,
                    subscribed: None,
                    replay: Default::default(),
                    observation: None,
                    operator: false,
                };
                let result = dispatch(&node, &mut session, Ok(command)).await?;
                Ok(json!({"result":result}))
            }
        },
    )
    .await;
    Ok(())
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
        observation: None,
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
                if session.subscribed.is_some() || session.observation.is_some() { authority.current(&node, &session)?; }
                if guest.is_some() {
                    if authority.principal(&node, &session).is_ok() { guest = None; }
                    else { ensure!(opened.elapsed() < GUEST_LIFETIME, "a device that is not a member may stay connected for 15 minutes"); }
                }
                if let Some(observation) = &session.observation { observation.refresh(); }
                tokio::time::timeout(HANDSHAKE_TIMEOUT, socket.send(Message::Ping(Vec::new().into()))).await.context("client heartbeat send timed out")??;
            }
            changed = membership.changed() => {
                changed.context("membership state closed")?;
                calls.check_authority(&node, &session, &authority)?;
                // A removed device loses its subscription at once, not at the next heartbeat; one
                // whose management permission changed reconnects to pick up the new principal.
                if session.subscribed.is_some() || session.observation.is_some() {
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
    conversation_id: Option<String>,
    started: std::time::Instant,
}

impl UserAction {
    fn of(input: &ClientInput) -> Option<Self> {
        let started = std::time::Instant::now();
        let Ok(command) = input else {
            return Some(Self {
                method: "unknown",
                command: None,
                conversation_id: None,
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
                conversation_id: None,
                started,
            });
        };
        let params = business.params().value();
        let field = |value: &Value| value.as_str().map(str::to_owned);
        Some(Self {
            method,
            command: matches!(business, BusinessCommand::WorkspaceCommand(_))
                .then(|| field(&params["command"]["kind"]))
                .flatten(),
            conversation_id: field(&params["conversation_id"]),
            started,
        })
    }

    fn log(self, session: &Session, result: &Result<Value>) {
        let Self {
            method,
            command,
            conversation_id,
            started,
        } = self;
        let duration_ms = started.elapsed().as_millis() as u64;
        let (device, operator) = (session.device_id.as_str(), session.operator);
        match result {
            Ok(_) => tracing::info!(
                event = "user.action",
                method,
                command = command.as_deref(),
                conversation_id = conversation_id.as_deref(),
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
                    conversation_id = conversation_id.as_deref(),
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
        ClientCommand::Diagnostics(params) => {
            let params = params.into_value();
            node_operator(node, session).await?;
            let principal = principal(node, session).await?;
            let range = (params["since_ms"].as_i64(), params["until_ms"].as_i64());
            node.diagnostics(&principal.network_id, range).await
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
            node.confirm_writable(&principal.network_id, &session.device_id)
                .await?;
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
        ClientCommand::TestCodexAppServer(_params) => {
            node_operator(node, session).await?;
            Ok(json!(node.codex.test().await.sanitized()))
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
        ClientCommand::TriageSettings(_params) => {
            node_operator(node, session).await?;
            node.triage_settings().await
        }
        ClientCommand::ConfigureTriage(params) => {
            let params = params.into_value();
            node_operator(node, session).await?;
            node.configure_triage(params).await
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
        ClientCommand::TestWebhook(_params) => {
            node_operator(node, session).await?;
            node.test_webhook().await
        }
        ClientCommand::CreateDecisionToken(params) => {
            let params = params.into_value();
            node_operator(node, session).await?;
            node.create_decision_token(params["label"].as_str().unwrap_or_default())
                .await
        }
        ClientCommand::RevokeDecisionToken(params) => {
            let params = params.into_value();
            node_operator(node, session).await?;
            node.revoke_decision_token(text(&params, "token_id")?).await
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
            // The browser sends the vector it has already shown; a lagging entry asks its peers now.
            let principal = principal(node, session).await?;
            session.subscribed = Some(principal.can_manage);
            let vector: std::collections::BTreeMap<String, u64> = {
                let network = principal.network_id.clone();
                node.store
                    .call("subscribe_heads", move |store| store.heads(&network))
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
            // Pushes that are not events cannot be replayed: a client that saw another count
            // than now, or another boot, missed one and reads everything again.
            let replay = match (params["vector"].as_object(), params.get("notices")) {
                (Some(_), Some(seen)) if *seen != notices => Replay::Resync,
                (Some(seen), _) => missed(node, &principal.network_id, seen, &vector).await?,
                (None, _) => Replay::None,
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
            let watched_scope = matches!(&params, Ok(BusinessCommand::Conversation(_)))
                .then(|| {
                    command::business_params(&params).value()["conversation_id"]
                        .as_str()
                        .map(String::from)
                })
                .flatten();
            let snapshot_request = watched_scope
                .as_ref()
                .map(|_| snapshot::Request::parse(command::business_params(&params).value()))
                .transpose()?
                .flatten();
            let access = Access::User {
                network_id: principal.network_id,
                scope: crate::runtime::UserScope::Network,
            };
            let mut result = node.rpc(access.clone(), params).await?;
            if include_session_path {
                result["session_path"] = session
                    .transport
                    .as_ref()
                    .map_or(Value::Null, SessionTransport::sample_path);
            }
            if let Some(scope) = watched_scope {
                // The old lease goes only after the new one holds, so a stream keeps its cursor.
                let _previous = session.observation.take();
                let targets = result["observation_targets"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|value| value.as_str().map(String::from))
                    .collect();
                match node.observe_conversation(&access, &scope, targets).await {
                    Ok(observation) => session.observation = Some(observation),
                    Err(error) => result["observation_error"] = json!(error.to_string()),
                }
                if let Some(request) = snapshot_request {
                    result =
                        request.respond(&node.identity, access.network_id(), &scope, result)?;
                }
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
            let principal = principal(node, session).await?;
            Ok(
                json!({"entrances":node.entrances(&principal.network_id).await?,
                "gateways":node.mesh_gateways().await?}),
            )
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
                let mut pending = serde_json::to_value({
                    let device = session.device_id.clone();
                    node.store
                        .call("pending_joins", move |store| store.pending_joins(&device))
                        .await
                }?)?;
                // A join waits on the Node whose invite it used; managers see it from any entry.
                if let Some(local) = pending.as_array_mut() {
                    for remote in node.remote_joins(&session.device_id).await {
                        if !local
                            .iter()
                            .any(|known| known["join_id"] == remote["join_id"])
                        {
                            local.push(remote);
                        }
                    }
                }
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
                result["addresses"] = json!(
                    node.store
                        .call("address_book", |store| store.address_book())
                        .await?
                );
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
                node.forward_join_approval(&session.device_id, &params)
                    .await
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
                    .call("heads", move |store| store.heads(&network))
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
async fn missed(
    node: &Runtime,
    network: &str,
    seen: &serde_json::Map<String, Value>,
    heads: &std::collections::BTreeMap<String, u64>,
) -> Result<Replay> {
    let behind: Vec<(String, u64)> = heads
        .iter()
        .filter_map(|(author, head)| {
            let have = seen.get(author).and_then(Value::as_u64).unwrap_or(0);
            (have < *head).then(|| (author.clone(), have))
        })
        .collect();
    let count: u64 = behind
        .iter()
        .map(|(author, have)| heads[author] - have)
        .sum();
    if count == 0 {
        return Ok(Replay::None);
    }
    if count > PUSH_BURST as u64 {
        return Ok(Replay::Resync);
    }
    let network = network.to_owned();
    node.store
        .read("subscribe_replay", move |store| {
            let mut changes = Vec::new();
            for (author, have) in behind {
                for signed in store.events_from(&network, &author, have + 1, PUSH_BURST)? {
                    let event: crate::model::Event = serde_json::from_str(&signed.canonical_body)?;
                    changes.push(json!({"type":"changed","conversation_id":event.scope_id,
                        "event_hash":signed.hash,"author":event.author,"seq":event.seq}));
                }
            }
            Ok(if changes.len() > PUSH_BURST {
                Replay::Resync
            } else {
                Replay::Events(changes)
            })
        })
        .await
}

/// A conversation change goes out as the records it touched; one this session cannot build
/// asks the client to re-read that conversation.
async fn pushed(node: &Runtime, network: &str, client: &str, payload: Value) -> Value {
    if payload["type"] != "changed" || !payload["conversation_id"].is_string() {
        return payload;
    }
    let mut pushed = conversation_push(node, network, client, &payload).await;
    if let Some(notices) = payload.get("notices") {
        pushed["notices"] = notices.clone();
    }
    // The client advances its vector by the event a push carries.
    if let Some(hash) = payload["event_hash"].as_str() {
        let (author, seq) = match (payload.get("author"), payload.get("seq")) {
            (Some(author), Some(seq)) => (author.clone(), seq.clone()),
            _ => event_position(node, network, hash).await,
        };
        pushed["author"] = author;
        pushed["seq"] = seq;
    }
    pushed
}

async fn event_position(node: &Runtime, network: &str, hash: &str) -> (Value, Value) {
    let (network, hash) = (network.to_owned(), hash.to_owned());
    node.store
        .read("push_event_position", move |store| {
            let Some(envelope) = store.event(&network, &hash)? else {
                return Ok((Value::Null, Value::Null));
            };
            let event: crate::model::Event = serde_json::from_str(&envelope.canonical_body)?;
            Ok((json!(event.author), json!(event.seq)))
        })
        .await
        .unwrap_or((Value::Null, Value::Null))
}

async fn conversation_push(node: &Runtime, network: &str, client: &str, payload: &Value) -> Value {
    match node.changed_records(network, client, payload).await {
        Ok(Some(records)) => records,
        Ok(None) => json!({"type":"changed","conversation_id":payload["conversation_id"]}),
        Err(error) => {
            tracing::debug!(%error, "change pushed as a reload");
            json!({"type":"changed","conversation_id":payload["conversation_id"]})
        }
    }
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
        observation: None,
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
    let original_receipt = matches!(command, Ok(BusinessCommand::InputReceipt(_)));
    let inject = matches!(
        command,
        Ok(BusinessCommand::Message(_)
            | BusinessCommand::Notifications(_)
            | BusinessCommand::RegisterPush(_)
            | BusinessCommand::UnregisterPush(_)
            | BusinessCommand::Ack(_)
            | BusinessCommand::WorkspaceCommandReceipt(_)
            | BusinessCommand::SignedReceipt(_)
            | BusinessCommand::InputReceipt(_))
    );
    let params = command::business_params_mut(command);
    let input = params.value();
    if original_receipt && let Some(signer) = input.pointer("/original_input/attestation/device_id")
    {
        ensure!(
            signer.as_str() == Some(subject),
            "the original input is signed by another device"
        );
    }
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
    if inject {
        params.bind_client(subject);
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

struct JoinLink {
    net: Arc<Net>,
    entry: String,
}
impl JoinLink {
    /// A link to the ticket's entry Node, dialed at the addresses and relay the ticket carries
    /// and where the mesh or the configured relays find it.
    async fn open(node: &Runtime, ticket: &Ticket) -> Result<Self> {
        let entry = ticket.entry_id();
        let token = net::relay_token(&ticket.invite_hash());
        let network = &node.config.network;
        let config = NetworkConfig {
            bind: network.bind.map(|address| SocketAddr::new(address.ip(), 0)),
            ..NetworkConfig::default()
        };
        // iroh reads a relay's token only when it first connects, and it connects to a relay in
        // its map on its own once bound, so the relays go in once their tokens are known.
        let link = Arc::new(Net::bind(&node.identity.secret_key_hex, &config, 0, vec![]).await?);
        let db = node.data_dir.join("mesh.sqlite3");
        let hints = net::link_addr(&ticket.entry).await?;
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
                let record = net::mesh::find_through(&link, &network.mesh, &db, &entry).await;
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
        for (url, credential) in &relays {
            link.insert_relay(url.clone(), credential.clone()).await;
        }
        let mut addrs: Vec<TransportAddr> = entry_addr
            .map(|addr| addr.addrs.into_iter().collect())
            .unwrap_or_default();
        addrs.extend(hints.ip_addrs().copied().map(TransportAddr::Ip));
        addrs.extend(relays.into_iter().map(|(url, _)| TransportAddr::Relay(url)));
        link.learn(&EndpointAddr::from_parts(net::endpoint_id(&entry)?, addrs))
            .await;
        Ok(Self { net: link, entry })
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let request = json!({"method":method,"params":params});
        let reply = self
            .net
            .request(&self.entry, net::JOIN, &request, CALL_TIMEOUT)
            .await?;
        Ok(reply["result"].clone())
    }
}

/// `vibeface join`: this Node asks the ticket's entry to admit it and waits for approval.
pub async fn join_network(dir: &Path, link: &str, name: &str) -> Result<NetworkState> {
    let node = Runtime::open(dir).await?;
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
    link.net.close().await;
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
    node: &Runtime,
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
                    state.project()?.node(&device)?;
                    node.install_membership(state.clone()).await?;
                    let addresses: Vec<net::SignedAddress> =
                        serde_json::from_value(status["addresses"].clone()).unwrap_or_default();
                    node.merge_addresses(&request.network_id, addresses).await?;
                    client.net.close().await;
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
async fn receive_value(socket: &mut ClientSocket, channel: &mut Channel) -> Result<Vec<u8>> {
    loop {
        if let Some(value) = channel.open_record(&next_binary(socket).await?)? {
            return Ok(value);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn forwarded_and_http_slots_share_the_same_budget() {
        let semaphore = Arc::new(tokio::sync::Semaphore::new(1));
        let permit = super::try_client_slot(&semaphore).expect("first slot");
        assert!(super::try_client_slot(&semaphore).is_none());
        drop(permit);
        assert!(super::try_client_slot(&semaphore).is_some());
    }

    #[test]
    fn forwarded_streams_leave_a_reserve_for_local_sessions() {
        let semaphore = Arc::new(tokio::sync::Semaphore::new(4));
        let held: Vec<_> = (0..2)
            .map(|_| super::try_forwarded_slot(&semaphore, 2).expect("below the forwarded limit"))
            .collect();
        assert!(
            super::try_forwarded_slot(&semaphore, 2).is_none(),
            "the last two slots are not for forwarded streams"
        );
        let local: Vec<_> = (0..2)
            .map(|_| super::try_client_slot(&semaphore).expect("the reserve is for local sessions"))
            .collect();
        assert!(super::try_client_slot(&semaphore).is_none());
        drop((held, local));
    }

    async fn dispatch_wire_fixture(
        node: &Arc<Runtime>,
        session: &mut Session,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        dispatch(
            node,
            session,
            command::decode_client(method, Params::new(params)?),
        )
        .await
    }

    use super::*;
    use crate::identity::{Genesis, Member, Revocation};
    use crate::runtime::test_support::{initialize_node, manager_settings};

    #[tokio::test]
    async fn forwarded_client_frames_preserve_wire_and_read_boundaries() -> Result<()> {
        use iroh::{Endpoint, RelayMode, endpoint::presets};
        use std::net::Ipv4Addr;

        async fn endpoint(alpns: Vec<Vec<u8>>) -> Result<Endpoint> {
            Ok(Endpoint::builder(presets::Minimal)
                .alpns(alpns)
                .relay_mode(RelayMode::Disabled)
                .clear_ip_transports()
                .bind_addr((Ipv4Addr::LOCALHOST, 0))?
                .bind()
                .await?)
        }

        tokio::time::timeout(Duration::from_secs(10), async {
            let dialer = endpoint(vec![]).await?;
            let listener = endpoint(vec![net::CLIENT.to_vec()]).await?;
            let addr = EndpointAddr::from_parts(
                listener.id(),
                [TransportAddr::Ip(listener.bound_sockets()[0])],
            );
            let (sender, receiver) = tokio::join!(dialer.connect(addr, net::CLIENT), async {
                listener
                    .accept()
                    .await
                    .context("no client connection")?
                    .await
                    .context("client connection failed")
            });
            let (sender, receiver) = (sender?, receiver?);
            let (mut send, mut recv) = sender.open_bi().await?;
            let wire = [
                0, 0, 0, 0, 1, b'x', // Binary.
                1, 0, 0, 0, 2, 0xc3, 0xa9, // Text.
                2, 0, 0, 0, 0, // Empty Ping.
                3, 0, 0, 0, 1, b'y', // Pong.
                0, 0, 0, 0, 0, // Empty Binary.
            ];
            send.write_all(&wire[..2]).await?;
            let (reply, incoming) = receiver.accept_bi().await?;
            let mut socket = ClientSocket::forwarded(reply, incoming);
            let poll_timeout = Duration::from_millis(10);
            assert!(
                tokio::time::timeout(poll_timeout, socket.next())
                    .await
                    .is_err()
            );
            send.write_all(&wire[2..HEADER_BYTES]).await?;
            assert!(
                tokio::time::timeout(poll_timeout, socket.next())
                    .await
                    .is_err()
            );
            send.write_all(&wire[HEADER_BYTES..]).await?;
            send.finish()?;

            for expected in [
                Message::Binary(vec![b'x'].into()),
                Message::Text("é".into()),
                Message::Ping(Default::default()),
                Message::Pong(vec![b'y'].into()),
                Message::Binary(Default::default()),
            ] {
                let received = socket.next().await.context("client frame missing")??;
                assert_eq!(received, expected);
                socket.send(received).await?;
            }
            assert!(socket.next().await.is_none());
            socket.send(Message::Close(None)).await?;
            let mut raw_reply = vec![0; wire.len()];
            recv.read_exact(&mut raw_reply).await?;
            assert_eq!(raw_reply, wire);
            assert!(matches!(
                recv.read_exact(&mut [0]).await,
                Err(ReadExactError::FinishedEarly(0))
            ));

            for (wire, expected) in [
                (&[0, 0][..], "stream finished early (2 bytes read)"),
                (
                    &[4, 0, 0, 0, 2, 0xff],
                    "stream finished early (1 bytes read)",
                ),
                (&[4, 0, 16, 0, 1], "client frame too large"),
                (&[4, 0, 0, 0, 1, 0xff], "unknown forwarded client frame"),
                (&[1, 0, 0, 0, 1, 0xff], "invalid utf-8 sequence"),
            ] {
                let (mut send, _recv) = sender.open_bi().await?;
                send.write_all(wire).await?;
                send.finish()?;
                let (reply, incoming) = receiver.accept_bi().await?;
                let mut socket = ClientSocket::forwarded(reply, incoming);
                let error = socket
                    .next()
                    .await
                    .context("client frame error missing")?
                    .unwrap_err()
                    .to_string();
                assert!(error.contains(expected), "{error}");
                assert!(socket.next().await.is_none());
            }
            Ok(())
        })
        .await?
    }

    fn test_session(device_id: String) -> Session {
        Session {
            device_id,
            transport: None,
            cookie: None,
            subscribed: None,
            replay: Default::default(),
            observation: None,
            operator: false,
        }
    }

    /// A client that resubscribes with the vector it showed gets what it missed: the events
    /// themselves, each carrying its author and seq, or one resync when there are too many.
    /// Only a member gets a relay grant; a Node that runs no relay grants nothing.
    #[tokio::test]
    async fn resubscribing_replays_missed_events_and_relay_grants_need_a_member() -> Result<()> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("subscribe-replay-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let identity = LocalIdentity::generate();
        let config = crate::config::Config::local("127.0.0.1:0".parse()?, vec![], false);
        initialize_node(&dir, &config, &identity)?;
        let node = Arc::new(Runtime::open(&dir).await?);
        let result = async {
            node.install_membership(identity.sign_network_fixture(1, vec![identity.device_id()?])?)
                .await?;
            let network = identity.fixture_network_id()?;
            let author = identity.device_id()?;
            let create = |count: usize| {
                let (identity, network) = (identity.clone(), network.clone());
                node.store.call("replay.fixture", move |store| {
                    for _ in 0..count {
                        let scope = uuid::Uuid::new_v4().to_string();
                        let owner =
                            identity.owner_fixture(&network, &scope, &identity.device_id()?)?;
                        store.create_conversation(
                            &identity,
                            &network,
                            &scope,
                            "C",
                            owner,
                            crate::clock::now_ms(),
                        )?;
                    }
                    Ok(())
                })
            };
            create(2).await?;
            let head = |node: Arc<Runtime>, network: String, author: String| async move {
                node.store
                    .call("replay.heads", move |store| store.heads(&network))
                    .await
                    .map(|heads| heads[&author].0)
            };
            let seen = head(node.clone(), network.clone(), author.clone()).await?;
            create(1).await?;
            let now = head(node.clone(), network.clone(), author.clone()).await?;
            let mut browser = test_session(identity.fixture_admin().device_id()?);
            let reply = dispatch_wire_fixture(
                &node,
                &mut browser,
                "subscribe",
                json!({"vector":{(author.clone()):seen}}),
            )
            .await?;
            assert_eq!(reply["replay"], "events");
            assert_eq!(browser.replay.len() as u64, now - seen);
            let mut expected = seen;
            for change in browser.replay.drain(..) {
                expected += 1;
                assert_eq!(
                    (change["author"].as_str(), change["seq"].as_u64()),
                    (Some(author.as_str()), Some(expected))
                );
                let pushed = pushed(&node, &network, &browser.device_id, change).await;
                assert_eq!(pushed["author"], author, "{pushed}");
                assert_eq!(pushed["seq"], expected);
            }
            let reply = dispatch_wire_fixture(
                &node,
                &mut browser,
                "subscribe",
                json!({"vector":{(author.clone()):now}}),
            )
            .await?;
            assert_eq!(reply["replay"], "none");
            assert!(browser.replay.is_empty());
            // A reread is not an event: a client that missed one while away reads everything.
            let notices = reply["notices"].clone();
            let resubscribe =
                |notices: Value| json!({"vector":{(author.clone()):now},"notices":notices});
            let reply = dispatch_wire_fixture(
                &node,
                &mut browser,
                "subscribe",
                resubscribe(notices.clone()),
            )
            .await?;
            assert_eq!(reply["replay"], "none");
            node.publish_reread(&network);
            let check = dispatch_wire_fixture(
                &node,
                &mut browser,
                "subscribe",
                json!({"vector":{(author.clone()):now}}),
            )
            .await?;
            assert_eq!(
                check["replay"], "none",
                "a catch-up check carries no notices, so one in flight rereads nothing"
            );
            let reply = dispatch_wire_fixture(
                &node,
                &mut browser,
                "subscribe",
                resubscribe(notices.clone()),
            )
            .await?;
            assert_eq!(reply["replay"], "resync");
            let notices = reply["notices"].clone();
            assert_eq!(
                Vec::from(browser.replay.clone()),
                vec![json!({"type":"resync","notices":notices})]
            );
            let reply = dispatch_wire_fixture(
                &node,
                &mut browser,
                "subscribe",
                resubscribe(notices.clone()),
            )
            .await?;
            assert_eq!(reply["replay"], "none");
            let restarted = json!({"boot":"another start","n":notices["n"]});
            let reply =
                dispatch_wire_fixture(&node, &mut browser, "subscribe", resubscribe(restarted))
                    .await?;
            assert_eq!(reply["replay"], "resync", "the Node restarted");
            let reply = dispatch_wire_fixture(&node, &mut browser, "subscribe", json!({})).await?;
            assert_eq!(reply["replay"], "none");
            create(PUSH_BURST).await?;
            let reply = dispatch_wire_fixture(
                &node,
                &mut browser,
                "subscribe",
                json!({"vector":{(author.clone()):now}}),
            )
            .await?;
            assert_eq!(reply["replay"], "resync");
            assert_eq!(
                Vec::from(browser.replay.clone()),
                vec![json!({"type":"resync","notices":reply["notices"]})]
            );

            let endpoint = LocalIdentity::generate().device_id()?;
            let none = dispatch_wire_fixture(
                &node,
                &mut browser,
                "relay_grant",
                json!({"endpoint":endpoint}),
            )
            .await?;
            assert_eq!(
                none,
                json!({"relay_url":null,"grant":null,"expires_at_ms":null,"now_ms":none["now_ms"]})
            );
            assert!(none["now_ms"].is_u64());
            let mut stranger = test_session(LocalIdentity::generate().device_id()?);
            assert!(
                dispatch_wire_fixture(
                    &node,
                    &mut stranger,
                    "relay_grant",
                    json!({"endpoint":endpoint})
                )
                .await
                .is_err()
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        node.shutdown().await;
        drop(node);
        let _ = std::fs::remove_dir_all(dir);
        result
    }

    /// A ticket entry known only by device ID, found on the mesh or through relays.
    fn entry_only(device_id: &str) -> vibeface_secure::link::NodeLink {
        vibeface_secure::link::NodeLink::new(device_id, vec![], None).unwrap()
    }

    #[tokio::test]
    async fn slow_dispatch_resets_idle_but_idle_and_partial_messages_still_expire() -> Result<()> {
        use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::protocol::Role};

        async fn connect(
            node: Arc<Runtime>,
            admin: &LocalIdentity,
        ) -> Result<(FrameClient, tokio::task::JoinHandle<Result<()>>)> {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let (client, accepted) = tokio::join!(
                tokio::net::TcpStream::connect(listener.local_addr()?),
                listener.accept()
            );
            // Real clients get this from `connect_async`; with Nagle on, Linux holds a small
            // request behind the client's unacknowledged pong for up to 40ms.
            let client = client?;
            client.set_nodelay(true)?;
            let client =
                WebSocketStream::from_raw_socket(MaybeTlsStream::Plain(client), Role::Client, None)
                    .await;
            let server = WebSocketStream::from_raw_socket(
                MaybeTlsStream::Plain(accepted?.0),
                Role::Server,
                None,
            )
            .await;
            let target = node.identity.device_id()?;
            let serving = tokio::spawn(serve_session(
                node,
                ClientSocket::Client(Box::new(server)),
                None,
                SessionTransport::WebSocket,
            ));
            Ok((
                FrameClient::from_socket(ClientSocket::Client(Box::new(client)), admin, &target)
                    .await?,
                serving,
            ))
        }

        /// Sends a ping and then `frames` in one flush and waits for the pong. The server
        /// writes the pong inside the read that hands it the next buffered frame, so once the
        /// pong is back it has read every frame in order, even one whose dispatch then blocks.
        /// Returns whether a heartbeat ping arrived first: tungstenite answers that with a pong
        /// of its own, which is then still on the wire.
        async fn ping(client: &mut FrameClient, frames: &[Vec<u8>]) -> Result<bool> {
            let ClientSocket::Client(socket) = &mut client.socket else {
                unreachable!()
            };
            socket.feed(NativeMessage::Ping(Vec::new().into())).await?;
            for frame in frames {
                socket
                    .feed(NativeMessage::Binary(frame.clone().into()))
                    .await?;
            }
            socket.flush().await?;
            let mut heartbeat = false;
            loop {
                match client
                    .socket
                    .next()
                    .await
                    .context("client disconnected")??
                {
                    Message::Pong(_) => return Ok(heartbeat),
                    Message::Ping(_) => heartbeat = true,
                    other => bail!("unexpected {other:?} before the pong"),
                }
            }
        }

        /// Jumps the clock while nothing is on the wire and lets the heartbeat run, then returns
        /// to real time: a paused runtime that waits on a socket auto-advances to the next timer.
        async fn jump(duration: Duration) {
            tokio::time::pause();
            tokio::time::advance(duration).await;
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            tokio::time::resume();
        }

        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("client-idle-{}", uuid::Uuid::new_v4()));
        crate::control::prepare_start(&dir)?;
        let node = Arc::new(Runtime::open(&dir).await?);
        let admin = LocalIdentity::generate();
        node.install_membership(NetworkState::new(Genesis::create(
            &LocalIdentity::generate(),
            Member::client(&admin, "admin", true)?,
            Member::node(&node.identity, "node")?,
        )?)?)
        .await?;
        let result = async {
            let (mut client, serving) = connect(node.clone(), &admin).await?;
            client.call("authenticate", json!({})).await?;
            let save = node.config_save.lock().await;
            let slow = client
                .channel
                .seal_message(&serde_json::to_vec(&WireRequest {
                    id: "slow".into(),
                    method: "configure_node".into(),
                    params: json!({"roots":[],"manager":null}),
                })?)?;
            ping(&mut client, &slow).await?;
            jump(IDLE_TIMEOUT + HEARTBEAT).await;
            drop(save);
            let reply: Value = serde_json::from_slice(
                &receive_value(&mut client.socket, &mut client.channel).await?,
            )?;
            assert_eq!(reply["id"], "slow");
            assert!(reply["error"].is_null(), "{reply}");
            jump(HEARTBEAT).await;
            assert!(
                !serving.is_finished(),
                "a completed slow dispatch starts a fresh idle interval"
            );
            client.call("authenticate", json!({})).await?;
            // Nothing of the client's may still be on the wire when the clock jumps.
            while ping(&mut client, &[]).await? {}
            jump(IDLE_TIMEOUT + HEARTBEAT).await;
            assert!(
                serving
                    .await?
                    .unwrap_err()
                    .to_string()
                    .contains("client channel idle")
            );

            let (mut client, serving) = connect(node.clone(), &admin).await?;
            client.call("authenticate", json!({})).await?;
            client.call("subscribe", json!({})).await?;
            while ping(&mut client, &[]).await? {}
            jump(IDLE_TIMEOUT + HEARTBEAT).await;
            assert!(
                !serving.is_finished(),
                "a subscribed session survives browser inactivity beyond 90 seconds"
            );
            let authenticated = client.call("authenticate", json!({})).await?;
            assert_eq!(authenticated["principal"]["source"], "membership");
            while ping(&mut client, &[]).await? {}
            jump(SUBSCRIBED_IDLE_TIMEOUT - HEARTBEAT).await;
            assert!(
                !serving.is_finished(),
                "activity on the same socket starts a fresh subscribed idle interval"
            );
            jump(HEARTBEAT * 2).await;
            assert!(
                serving
                    .await?
                    .unwrap_err()
                    .to_string()
                    .contains("client channel idle")
            );

            let guest = LocalIdentity::generate();
            let (mut client, serving) = connect(node.clone(), &guest).await?;
            while ping(&mut client, &[]).await? {}
            jump(IDLE_TIMEOUT + HEARTBEAT).await;
            assert!(
                serving
                    .await?
                    .unwrap_err()
                    .to_string()
                    .contains("client channel idle")
            );

            let (mut client, serving) = connect(node.clone(), &admin).await?;
            client.call("authenticate", json!({})).await?;
            client.call("subscribe", json!({})).await?;
            let records = client.channel.seal_message(&vec![b'x'; 70_000])?;
            assert!(records.len() > 1);
            send_frame(&mut client.socket, records[0].clone()).await?;
            ping(&mut client, &[]).await?;
            for _ in 0..4 {
                jump(HEARTBEAT).await;
                ping(&mut client, &[]).await?;
            }
            jump(HEARTBEAT * 2).await;
            let error = serving.await?.unwrap_err().to_string();
            assert!(error.contains("fragmented message timed out"), "{error}");
            Ok::<_, anyhow::Error>(())
        }
        .await;
        node.shutdown().await;
        drop(node);
        std::fs::remove_dir_all(dir)?;
        result
    }

    #[test]
    fn join_links_from_the_app_or_a_bare_ticket_name_the_same_ticket() {
        let ticket = Ticket::new(
            entry_only(&LocalIdentity::generate().device_id().unwrap()),
            [7; 32],
        )
        .unwrap();
        let text = ticket.encode().unwrap();
        for link in [format!("vibeface://join/{text}"), format!(" {text} ")] {
            assert_eq!(parse_join_link(&link).unwrap(), ticket, "{link}");
        }
        for link in [
            format!("http://192.168.1.10:4790/join#{text}"),
            format!("vibeface://join?link={text}"),
            format!("vibeface://join/{text}?x=1"),
            format!("vibeface://other/{text}"),
        ] {
            assert!(parse_join_link(&link).is_err(), "{link}");
        }
    }

    /// A public or bootstrap Node never joins a personal network; its owner still runs its relay
    /// and shares its link, while network methods say why they cannot answer.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_owner_operates_a_node_outside_any_personal_network() -> Result<()> {
        use crate::config::{self, Config};
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("operator-no-network-{}", uuid::Uuid::new_v4()));
        config::private_dir(&dir)?;
        let mut configuration = Config::local("127.0.0.1:0".parse()?, vec![], false);
        configuration.providers.codex_app_server.socket = Some(dir.join("unavailable.sock"));
        initialize_node(&dir, &configuration, &LocalIdentity::generate())?;
        let node = Arc::new(Runtime::open(&dir).await?);
        let result = async {
            assert!(!node.has_membership().await?);
            let settings = operator_wire_call(&node, "relay_settings", json!({})).await?;
            assert_eq!(settings["volunteer"], false);
            let closed =
                operator_wire_call(&node, "configure_relay", json!({"volunteer":false})).await?;
            assert_eq!(closed["volunteer"], false);
            let shared = operator_wire_call(&node, "share_link", json!({})).await?;
            let link = vibeface_secure::link::NodeLink::parse(
                shared["link"].as_str().context("share link")?,
            )?;
            assert_eq!(link.device_id(), node.identity.device_id()?);
            let refused = operator_wire_call(&node, "confirm_writable", json!({}))
                .await
                .expect_err("writes need a personal network");
            assert!(
                format!("{refused:#}").contains("personal network is not installed"),
                "{refused:#}"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop(node);
        std::fs::remove_dir_all(&dir)?;
        result
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn node_joins_reach_the_entry_through_the_mesh_or_the_configured_relays() -> Result<()> {
        use crate::config::{self, Config};
        use iroh::protocol::{AcceptError, ProtocolHandler, Router};
        use iroh_relay::server::{Access, AccessControl, ClientRequest};
        use vibeface_secure::join::INVITE_DOMAIN;

        const OPERATOR_TOKEN: &str =
            "1111111111111111111111111111111111111111111111111111111111111111";
        const WRONG_TOKEN: &str =
            "2222222222222222222222222222222222222222222222222222222222222222";

        #[derive(Default)]
        struct PrivateRelay {
            attempts: std::sync::Mutex<Vec<(iroh::EndpointId, Option<String>)>>,
        }
        impl std::fmt::Debug for PrivateRelay {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("PrivateRelay")
            }
        }
        impl AccessControl for PrivateRelay {
            async fn on_connect(&self, request: &ClientRequest) -> Access {
                let token = request.auth_token();
                self.attempts
                    .lock()
                    .expect("relay attempts")
                    .push((request.endpoint_id(), token.clone()));
                let invite_token = net::relay_token(&vibeface_secure::join::invite_hash(&[7; 32]));
                let allowed = token.is_some_and(|token| {
                    net::same_token(&token, OPERATOR_TOKEN)
                        || net::same_token(&token, &invite_token)
                });
                if allowed {
                    Access::Allow
                } else {
                    Access::Deny { reason: None }
                }
            }
        }

        struct JoinServer(Arc<Runtime>);
        impl std::fmt::Debug for JoinServer {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("JoinServer")
            }
        }
        impl ProtocolHandler for JoinServer {
            async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
                let remote = net::device_id(&connection.remote_id());
                serve_join(self.0.clone(), connection, remote)
                    .await
                    .map_err(|error| {
                        AcceptError::from_err(std::io::Error::other(error.to_string()))
                    })
            }
        }

        async fn node(dir: &Path, network: NetworkConfig) -> Result<Arc<Runtime>> {
            config::private_dir(dir)?;
            let mut configuration = Config::local("127.0.0.1:0".parse()?, vec![], false);
            configuration.network = network;
            configuration.providers.codex_app_server.socket = Some(dir.join("unavailable.sock"));
            initialize_node(dir, &configuration, &LocalIdentity::generate())?;
            Ok(Arc::new(Runtime::open(dir).await?))
        }

        async fn check(
            node: &Runtime,
            ticket: &Ticket,
            access: &PrivateRelay,
            expected_token: Option<&str>,
        ) -> Result<()> {
            let link = JoinLink::open(node, ticket).await?;
            let result = async {
                assert_eq!(
                    link.call("join_check", json!({"secret":hex::encode(ticket.secret)}))
                        .await?,
                    json!({"invite":"open"})
                );
                assert_eq!(
                    link.net.path_kind(&ticket.entry_id()),
                    Some(net::PathKind::Relay)
                );
                assert_eq!(
                    link.call("join_check", json!({"secret":hex::encode([8; 32])}))
                        .await?,
                    json!({"invite":"expired"})
                );
                assert_eq!(
                    link.call("rpc", json!({"method":"nodes"}))
                        .await
                        .expect_err("a relay credential grants no RPC permission")
                        .to_string(),
                    "a join connection only joins"
                );
                assert!(!node.has_membership().await?);
                let own = net::endpoint_id(&node.identity.device_id()?)?;
                let attempts = access.attempts.lock().expect("relay attempts");
                let mut own_attempts = attempts.iter().filter(|(id, _)| *id == own).peekable();
                assert!(own_attempts.peek().is_some(), "the relay saw the joiner");
                assert!(
                    own_attempts.all(|(_, token)| token.as_deref() == expected_token),
                    "each relay receives only its own credential"
                );
                Ok::<_, anyhow::Error>(())
            }
            .await;
            link.net.close().await;
            result
        }

        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("private-relay-join-{}", uuid::Uuid::new_v4()));
        config::private_dir(&dir)?;
        let access = Arc::new(PrivateRelay::default());
        let relay = net::spawn_relay(
            "127.0.0.1:0".parse()?,
            access.clone(),
            None,
            None,
            Default::default(),
        )
        .await?;
        let relay_url = format!("http://{}", relay.addr);
        let mesh = |bootstrap: Vec<String>| net::mesh::MeshConfig {
            enabled: true,
            network: "join-test".into(),
            bootstrap,
            allow_private: true,
            advertise: vec![],
        };
        // An ordinary Node the others join the mesh through.
        let service = Arc::new(
            Net::bind(
                &LocalIdentity::generate().secret_key_hex,
                &NetworkConfig::default(),
                0,
                vec![],
            )
            .await?,
        );
        service
            .start_mesh(&mesh(vec![]), &dir.join("service-mesh.sqlite3"))
            .await?;
        let service_mesh = service.mesh().context("the service mesh")?;
        let service_router = service_mesh
            .accept(Router::builder(service.endpoint.clone()))
            .spawn();
        let bootstrap = |v4: bool| -> Result<String> {
            let port = service
                .endpoint
                .bound_sockets()
                .into_iter()
                .find(|address| address.is_ipv4() == v4)
                .context("mesh socket missing")?
                .port();
            let host = if v4 { "127.0.0.1" } else { "[::1]" };
            Ok(format!(
                "vibeface://node/{}?addr={host}:{port}",
                net::device_id(&service.endpoint.id())
            ))
        };
        let listed = |url: &str, token: Option<&str>| net::Relay {
            url: url.into(),
            token: token.map(Into::into),
        };
        let network = |bind, token| NetworkConfig {
            bind: Some(bind),
            relays: vec![listed(&relay_url, Some(token))],
            ..Default::default()
        };
        let target = node(
            &dir.join("target"),
            network("[::1]:0".parse()?, OPERATOR_TOKEN),
        )
        .await?;
        let joining = node(
            &dir.join("joining"),
            network("127.0.0.1:0".parse()?, OPERATOR_TOKEN),
        )
        .await?;
        let target_id = target.identity.device_id()?;
        target
            .install_membership(
                target
                    .identity
                    .sign_network_fixture(1, vec![target_id.clone()])?,
            )
            .await?;
        let admin = target.identity.fixture_admin();
        let ticket = Ticket::new(entry_only(&target_id), [7; 32])?;
        let mut record = InviteRecord {
            network_id: target.identity.fixture_network_id()?,
            invite_hash: ticket.invite_hash(),
            issuer: admin.device_id()?,
            expires_at_ms: crate::clock::now_ms() + 60_000,
            signature: String::new(),
        };
        record.signature = admin.sign_payload(INVITE_DOMAIN, &record.signing_payload()?)?;
        target
            .store
            .call("fixture_invite", move |store| {
                store.register_invite(&record, &record.issuer)
            })
            .await?;
        let target_net = Arc::new(
            Net::bind(
                &target.identity.secret_key_hex,
                &target.config.network,
                0,
                vec![],
            )
            .await?,
        );
        target_net
            .start_mesh(
                &mesh(vec![bootstrap(false)?]),
                &dir.join("target-mesh.sqlite3"),
            )
            .await?;
        let router = target_net
            .mesh()
            .context("the target mesh")?
            .accept(
                Router::builder(target_net.endpoint.clone())
                    .accept(net::JOIN, JoinServer(target.clone())),
            )
            .spawn();
        let result = async {
            tokio::time::timeout(Duration::from_secs(10), async {
                while target_net.addr().relay_urls().next().is_none() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .context("the target did not connect to the private relay")?;
            check(&joining, &ticket, &access, Some(OPERATOR_TOKEN)).await?;
            let stale_relay = "http://127.0.0.1:9";
            let invite_token = net::relay_token(&ticket.invite_hash());
            let home = net::relay_url(&relay_url)?;
            tokio::time::timeout(Duration::from_secs(15), async {
                while !service_mesh.records().iter().any(|entry| {
                    entry.record.device_id == target_id
                        && entry
                            .record
                            .relay_url
                            .as_deref()
                            .is_some_and(|url| net::relay_url(url).is_ok_and(|url| url == home))
                }) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .context("the mesh did not learn the target's home relay")?;
            for (name, on_mesh, relays, expected_token) in [
                (
                    "home-relay-from-the-mesh",
                    true,
                    vec![
                        listed(stale_relay, Some(WRONG_TOKEN)),
                        listed(&relay_url, None),
                    ],
                    Some(invite_token.as_str()),
                ),
                (
                    "configured-token-over-the-mesh",
                    true,
                    vec![listed(&relay_url, Some(OPERATOR_TOKEN))],
                    Some(OPERATOR_TOKEN),
                ),
                (
                    "configured-relay",
                    false,
                    vec![listed(&relay_url, None)],
                    Some(invite_token.as_str()),
                ),
            ] {
                let configuration = NetworkConfig {
                    bind: Some("127.0.0.1:0".parse()?),
                    relays,
                    mesh: if on_mesh {
                        mesh(vec![bootstrap(true)?])
                    } else {
                        Default::default()
                    },
                    ..Default::default()
                };
                let joining = node(&dir.join(name), configuration).await?;
                check(&joining, &ticket, &access, expected_token)
                    .await
                    .with_context(|| format!("relay case {name}"))?;
            }
            // Off the mesh and without a configured relay, the ticket's own hints reach the
            // entry: its home relay, given the invite token, or its direct address.
            let shared = target_net.share_link()?;
            assert_eq!(
                shared.relay.as_deref().map(net::relay_url).transpose()?,
                Some(home.clone())
            );
            let off_mesh = |bind: &str| -> Result<NetworkConfig> {
                Ok(NetworkConfig {
                    bind: Some(bind.parse()?),
                    ..Default::default()
                })
            };
            let relay_hint = vibeface_secure::link::NodeLink {
                addrs: vec![],
                ..shared.clone()
            };
            let joining = node(&dir.join("ticket-relay"), off_mesh("127.0.0.1:0")?).await?;
            check(
                &joining,
                &Ticket::new(relay_hint, [7; 32])?,
                &access,
                Some(invite_token.as_str()),
            )
            .await
            .context("ticket relay hint")?;
            let direct_hint = vibeface_secure::link::NodeLink {
                relay: None,
                ..shared
            };
            ensure!(
                !direct_hint.addrs.is_empty(),
                "the target shares no address"
            );
            let joining = node(&dir.join("ticket-addrs"), off_mesh("[::1]:0")?).await?;
            let link = JoinLink::open(&joining, &Ticket::new(direct_hint, [7; 32])?).await?;
            let reply = link
                .call("join_check", json!({"secret":hex::encode([7; 32])}))
                .await;
            let path = link.net.path_kind(&target_id);
            link.net.close().await;
            assert_eq!(reply?, json!({"invite":"open"}));
            assert_eq!(path, Some(net::PathKind::Direct));
            let denied = node(
                &dir.join("wrong-operator-token"),
                network("127.0.0.1:0".parse()?, WRONG_TOKEN),
            )
            .await?;
            let link = JoinLink::open(&denied, &ticket).await?;
            let denied_result = link
                .call("join_check", json!({"secret":hex::encode(ticket.secret)}))
                .await;
            link.net.close().await;
            assert!(net::Unanswered::is(
                &denied_result.expect_err("the relay must reject an invalid operator token")
            ));
            let denied_id = net::endpoint_id(&denied.identity.device_id()?)?;
            assert!(
                access
                    .attempts
                    .lock()
                    .expect("relay attempts")
                    .iter()
                    .any(|(id, token)| *id == denied_id && token.as_deref() == Some(WRONG_TOKEN)),
                "the relay received and refused the invalid operator token"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        router.shutdown().await?;
        target_net.close().await;
        service_router.shutdown().await?;
        service.close().await;
        relay.shutdown().await;
        // Windows refuses to delete a database that is still open, so every owner of the
        // Nodes' stores and the mesh tables lets go first.
        let meshes = [
            Arc::downgrade(&service_mesh),
            Arc::downgrade(&target_net.mesh().context("the target mesh")?),
        ];
        drop((
            router,
            service_router,
            service_mesh,
            service,
            target_net,
            target,
            joining,
        ));
        tokio::time::timeout(Duration::from_secs(5), async {
            while meshes.iter().any(|mesh| mesh.strong_count() > 0) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .context("a closed mesh stayed open")?;
        std::fs::remove_dir_all(dir)?;
        result
    }

    /// The payload of the next push this client receives.
    async fn next_push(client: &mut FrameClient) -> Result<Value> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let value: Value = serde_json::from_slice(
                    &receive_value(&mut client.socket, &mut client.channel).await?,
                )?;
                if value["type"] == "changed" {
                    return Ok(value["payload"].clone());
                }
            }
        })
        .await
        .context("no push arrived")?
    }

    #[tokio::test]
    async fn delivery_requires_a_current_managing_member_and_does_not_create_a_wallet_for_free_use()
    -> Result<()> {
        use crate::config::{self, Config};
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("delivery-principal-{}", uuid::Uuid::new_v4()));
        config::private_dir(&dir)?;
        let mut config = Config::local("127.0.0.1:0".parse()?, vec![], false);
        config.providers.codex_app_server.socket = Some(dir.join("unavailable-codex.sock"));
        initialize_node(&dir, &config, &LocalIdentity::generate())?;
        let node = Arc::new(Runtime::open(&dir).await?);
        let (root, admin, member, local) = (
            LocalIdentity::generate(),
            LocalIdentity::generate(),
            LocalIdentity::generate(),
            LocalIdentity::generate(),
        );
        let mut state = NetworkState::new(Genesis::create(
            &root,
            Member::client(&admin, "admin", true)?,
            Member::node(&node.identity, "node")?,
        )?)?;
        state.append(GovernanceEvent::grant(
            &admin,
            &state.project()?,
            Member::client(&member, "member", false)?,
        )?)?;
        let network = state.genesis.network_id.clone();
        node.install_membership(state.clone()).await?;
        let mut browser = test_session(member.device_id()?);
        assert_eq!(
            dispatch_wire_fixture(&node, &mut browser, "delivery", json!({"op":"status"})).await?["enabled"],
            false
        );
        assert!(!dir.join("delivery").exists());
        assert!(!dir.join("delivery-wallet.json").exists());
        let budgets =
            dispatch_wire_fixture(&node, &mut browser, "delivery", json!({"op":"budgets"})).await;
        assert!(
            budgets
                .err()
                .context("non-manager budget lookup succeeded")?
                .to_string()
                .contains("require a managing member")
        );
        let change =
            json!({"op":"configure","enabled":true,"charity_enabled":true,"paid_enabled":false});
        assert!(
            dispatch_wire_fixture(&node, &mut browser, "delivery", change.clone())
                .await
                .is_err()
        );
        assert!(
            dispatch_wire_fixture(
                &node,
                &mut browser,
                "delivery",
                json!({"op":"confirm","intent_id":uuid::Uuid::new_v4().to_string()})
            )
            .await
            .is_err()
        );
        node.local_access
            .publish_listener("http://127.0.0.1:0".into(), node.identity.device_id()?)?;
        let token = node
            .local_access
            .issue_from_local_setup(&node.identity.device_id()?, &network)?;
        let cookie = node.local_access.exchange(
            &token,
            &node.identity.device_id()?,
            &network,
            &local.device_id()?,
        )?;
        let mut local_session = test_session(local.device_id()?);
        local_session.cookie = Some(cookie);
        assert_eq!(
            dispatch_wire_fixture(&node, &mut local_session, "authenticate", json!({})).await?["principal"]
                ["source"],
            "local_session"
        );
        assert!(
            dispatch_wire_fixture(&node, &mut local_session, "delivery", change.clone())
                .await
                .is_err()
        );
        let mut manager = test_session(admin.device_id()?);
        let mut malformed = change.clone();
        malformed["unexpected"] = json!(true);
        for request in [
            malformed,
            json!({"op":"status","unexpected":true}),
            json!({"op":"confirm_batch","intent_ids":["one"]}),
            json!({"op":"flush_budget","budget_id":"ab".repeat(32),"batch_id":"cd".repeat(32)}),
        ] {
            let result = dispatch_wire_fixture(&node, &mut manager, "delivery", request).await;
            assert_eq!(
                result
                    .err()
                    .context("invalid delivery command succeeded")?
                    .to_string(),
                "invalid delivery request"
            );
        }
        assert_eq!(
            dispatch_wire_fixture(&node, &mut manager, "delivery", json!({"op":"status"})).await?["enabled"],
            false
        );
        assert!(!dir.join("delivery/service.sqlite3").exists());
        assert_eq!(
            dispatch_wire_fixture(&node, &mut manager, "delivery", change).await?["enabled"],
            true
        );
        assert!(!dir.join("delivery-wallet.json").exists());
        assert!(
            dispatch_wire_fixture(
                &node,
                &mut manager,
                "delivery",
                json!({"op":"unlock","passphrase":"not-a-remote-wallet-api"})
            )
            .await
            .is_err()
        );
        let replacement = LocalIdentity::generate();
        state.append(GovernanceEvent::grant(
            &admin,
            &state.project()?,
            Member::client(&replacement, "replacement", true)?,
        )?)?;
        state.append(GovernanceEvent::revoke(
            &replacement,
            &state.project()?,
            Revocation::new(&admin.device_id()?, None)?,
        )?)?;
        node.install_membership(state).await?;
        assert!(
            dispatch_wire_fixture(
                &node,
                &mut manager,
                "delivery",
                json!({"op":"reconcile","order_id":"ab".repeat(32)})
            )
            .await
            .is_err()
        );
        node.shutdown().await;
        drop(node);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn log_intake_needs_a_member_and_bounded_records_and_reading_needs_management()
    -> Result<()> {
        use crate::config::{self, Config};
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("log-intake-{}", uuid::Uuid::new_v4()));
        config::private_dir(&dir)?;
        let mut config = Config::local("127.0.0.1:0".parse()?, vec![], false);
        config.providers.codex_app_server.socket = Some(dir.join("unavailable-codex.sock"));
        config.providers.execution = [crate::providers::Provider::Codex].into();
        initialize_node(&dir, &config, &LocalIdentity::generate())?;
        let node = Arc::new(Runtime::open(&dir).await?);
        let (root, admin, member) = (
            LocalIdentity::generate(),
            LocalIdentity::generate(),
            LocalIdentity::generate(),
        );
        let mut state = NetworkState::new(Genesis::create(
            &root,
            Member::client(&admin, "admin", true)?,
            Member::node(&node.identity, "node")?,
        )?)?;
        state.append(GovernanceEvent::grant(
            &admin,
            &state.project()?,
            Member::client(&member, "browser", false)?,
        )?)?;
        node.install_membership(state).await?;
        let record =
            json!({"level":"error","event":"web.uncaught","message":"TypeError: x is undefined"});
        let mut stranger = test_session(LocalIdentity::generate().device_id()?);
        assert!(
            dispatch_wire_fixture(&node, &mut stranger, "log", json!({"records":[record]}))
                .await
                .is_err(),
            "a browser outside the network cannot write"
        );
        let mut browser = test_session(member.device_id()?);
        let oversized =
            json!({"level":"info","message":"x".repeat(crate::logging::MAX_RECORD_BYTES)});
        let refused =
            dispatch_wire_fixture(&node, &mut browser, "log", json!({"records":[oversized]}))
                .await
                .expect_err("an oversized record is refused");
        assert_eq!(
            concurrency::error_code(&refused),
            Some(crate::logging::Refused::REJECTED)
        );
        assert_eq!(
            dispatch_wire_fixture(&node, &mut browser, "log", json!({"records":[record]})).await?,
            json!({"accepted":1})
        );
        let phone = json!({"level":"info","event":"mobile.connection","message":"ready","fields":{"client_seq":1}});
        for source in [json!("node"), json!("desktop"), json!(1)] {
            let refused = dispatch_wire_fixture(
                &node,
                &mut browser,
                "log",
                json!({"records":[phone],"source":source}),
            )
            .await
            .expect_err("only web and mobile");
            assert_eq!(
                concurrency::error_code(&refused),
                Some(crate::logging::Refused::REJECTED),
                "{source}"
            );
        }
        let declared = json!({"records":[phone],"source":"mobile"});
        assert_eq!(
            dispatch_wire_fixture(&node, &mut browser, "log", declared.clone()).await?,
            json!({"accepted":1})
        );
        assert_eq!(
            dispatch_wire_fixture(&node, &mut browser, "log", declared).await?,
            json!({"accepted":0,"skipped":1,"max_seq":1}),
            "a resent sequence number is skipped"
        );
        assert!(
            dispatch_wire_fixture(&node, &mut browser, "logs", json!({}))
                .await
                .is_err(),
            "reading needs management"
        );
        let mut manager = test_session(admin.device_id()?);
        assert!(
            dispatch_wire_fixture(&node, &mut manager, "logs", json!({"level":"warn"})).await?["records"]
                .is_array()
        );
        assert!(
            dispatch_wire_fixture(&node, &mut manager, "logs", json!({"unknown":1}))
                .await
                .is_err()
        );
        node.shutdown().await;
        drop(node);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn node_settings_require_management_and_apply_without_restarting_or_losing_other_configuration()
    -> Result<()> {
        use crate::config::{self, Config};
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("node-settings-{}", uuid::Uuid::new_v4()));
        config::private_dir(&dir)?;
        let mut config = Config::local("127.0.0.1:4790".parse()?, vec![], false);
        config.providers.codex_app_server.socket = Some(dir.join("unavailable-codex.sock"));
        config.providers.execution = [crate::providers::Provider::Codex].into();
        initialize_node(&dir, &config, &LocalIdentity::generate())?;
        let node = Arc::new(Runtime::open(&dir).await?);
        let root = LocalIdentity::generate();
        let admin = LocalIdentity::generate();
        let client = LocalIdentity::generate();
        let mut state = NetworkState::new(Genesis::create(
            &root,
            Member::client(&admin, "admin", true)?,
            Member::node(&node.identity, "node")?,
        )?)?;
        state.append(GovernanceEvent::grant(
            &admin,
            &state.project()?,
            Member::client(&client, "browser", false)?,
        )?)?;
        let network = state.genesis.network_id.clone();
        node.install_membership(state).await?;
        for identity in [&client, &LocalIdentity::generate()] {
            let mut unauthorized = test_session(identity.device_id()?);
            assert!(
                dispatch_wire_fixture(&node, &mut unauthorized, "node_settings", json!({}))
                    .await
                    .is_err()
            );
            assert!(
                dispatch_wire_fixture(
                    &node,
                    &mut unauthorized,
                    "configure_node",
                    json!({"roots":[],"manager":null})
                )
                .await
                .is_err()
            );
        }
        let mut manager_session = test_session(admin.device_id()?);
        assert_eq!(
            dispatch_wire_fixture(&node, &mut manager_session, "info", json!({})).await?["connection_entry"],
            json!({"address":"http://127.0.0.1:4790","device_id":node.identity.device_id()?})
        );
        let initial =
            dispatch_wire_fixture(&node, &mut manager_session, "node_settings", json!({})).await?;
        assert_eq!(initial["settings"], json!({"roots":[],"manager":null}));
        for invalid in [
            json!({"provider":"unknown"}),
            json!({"provider":"codex","prompt":"must not run"}),
        ] {
            assert!(
                dispatch_wire_fixture(&node, &mut manager_session, "provider_probe", invalid)
                    .await
                    .is_err()
            );
        }
        let catalog = dispatch_wire_fixture(
            &node,
            &mut manager_session,
            "provider_models",
            json!({"provider":"pi"}),
        )
        .await?;
        assert_eq!(
            catalog,
            json!({"state":"unavailable","reason":"catalog_unavailable"})
        );
        let before = std::fs::read(dir.join("config.json"))?;
        for invalid in [
            json!({"roots":["relative-project"],"manager":null}),
            json!({"roots":[],"manager":null,"codex_bin":"arbitrary"}),
        ] {
            assert!(
                dispatch_wire_fixture(&node, &mut manager_session, "configure_node", invalid)
                    .await
                    .is_err()
            );
            assert_eq!(std::fs::read(dir.join("config.json"))?, before);
            assert!(node.settings_snapshot().roots.is_empty());
        }
        let project = dir.join("project");
        let workspace = std::path::PathBuf::from(
            initial["defaults"]["workspace"]
                .as_str()
                .context("default workspace missing")?,
        );
        config::private_dir(&project)?;
        assert!(!workspace.exists());
        let mut latest = Config::load(&dir)?;
        latest.network.relays.push(net::Relay {
            url: "https://relay.example/".into(),
            token: None,
        });
        latest.daily_decision_limit = 11;
        latest.save(&dir)?;
        let settings = crate::runtime::NodeSettings {
            roots: vec![project.clone(), project.join(".")],
            manager: Some(manager_settings(
                crate::providers::Provider::Cursor,
                workspace.clone(),
                "auto".into(),
            )),
        };
        let refused = dispatch_wire_fixture(
            &node,
            &mut manager_session,
            "configure_node",
            serde_json::to_value(&settings)?,
        )
        .await
        .expect_err("configure_node cannot turn the bot on");
        assert!(
            refused.to_string().contains("configure_provider"),
            "{refused}"
        );
        assert!(Config::load(&dir)?.manager.is_none());
        let choose_cursor =
            json!({"provider":"cursor","bot":true,"bin":dir.join("missing-cursor-sdk")});
        vibeface_bridge::platform::privatefs::link_dir(&project, &workspace)?;
        assert!(
            dispatch_wire_fixture(
                &node,
                &mut manager_session,
                "configure_provider",
                choose_cursor.clone()
            )
            .await
            .is_err(),
            "the default workspace must be a real directory"
        );
        vibeface_bridge::platform::privatefs::remove_dir_link(&workspace)?;
        let chosen = dispatch_wire_fixture(
            &node,
            &mut manager_session,
            "configure_provider",
            choose_cursor,
        )
        .await?;
        assert!(workspace.is_dir());
        assert_eq!(
            chosen["settings"]["manager"]["provider"], "cursor",
            "choosing the bot fills in the defaults"
        );
        assert_eq!(chosen["settings"]["manager"]["model"], "auto");
        assert_eq!(
            chosen["settings"]["manager"]["workspace"],
            json!(workspace.canonicalize()?)
        );
        assert_eq!(chosen["providers"][1]["roles"], json!(["agent"]));
        assert_eq!(chosen["providers"][0]["roles"], json!(["execution"]));
        let mut missing_workspace = settings.clone();
        missing_workspace.manager.as_mut().unwrap().workspace =
            dir.join("custom-workspace-not-created");
        assert!(
            dispatch_wire_fixture(
                &node,
                &mut manager_session,
                "configure_node",
                serde_json::to_value(missing_workspace)?
            )
            .await
            .is_err()
        );
        assert!(!dir.join("custom-workspace-not-created").exists());
        let saved = dispatch_wire_fixture(
            &node,
            &mut manager_session,
            "configure_node",
            serde_json::to_value(&settings)?,
        )
        .await?;
        assert!(workspace.is_dir());
        assert_eq!(saved["settings"]["roots"], json!([project.canonicalize()?]));
        assert_eq!(saved["readiness"]["manager"]["state"], "needs_setup");
        assert_eq!(
            saved["readiness"]["manager"]["issue"]["code"],
            "not_installed"
        );
        assert!(node.info().get("manager_available").is_none());
        let nodes = node
            .rpc(
                Access::User {
                    network_id: network,
                    scope: crate::runtime::UserScope::Network,
                },
                crate::command::business_fixture(json!({"method":"nodes"})),
            )
            .await?;
        assert_eq!(
            nodes["nodes"][0]["capabilities"]["roots"],
            json!([project.canonicalize()?])
        );
        assert_eq!(nodes["nodes"][0]["capabilities"]["manager"], "cursor");
        assert_eq!(
            nodes["nodes"][0]["capabilities"]["manager_state"],
            "needs_setup"
        );
        let persisted = Config::load(&dir)?;
        assert_eq!(persisted.network.relays, latest.network.relays);
        assert_eq!(persisted.daily_decision_limit, 11);
        assert_eq!(
            dispatch_wire_fixture(
                &node,
                &mut manager_session,
                "configure_node",
                serde_json::to_value(&settings)?
            )
            .await?["settings"],
            saved["settings"]
        );
        let mut codex_settings = settings.clone();
        codex_settings.manager.as_mut().unwrap().provider = crate::providers::Provider::Codex;
        assert!(
            dispatch_wire_fixture(
                &node,
                &mut manager_session,
                "configure_node",
                serde_json::to_value(&codex_settings)?,
            )
            .await
            .is_err(),
            "configure_node cannot move the bot"
        );
        let codex = dispatch_wire_fixture(
            &node,
            &mut manager_session,
            "configure_provider",
            json!({"provider":"codex","bot":true}),
        )
        .await?;
        let mut expected = saved["settings"].clone();
        expected["manager"]["provider"] = json!("codex");
        expected["manager"]["model"] = json!("");
        assert_eq!(
            codex["settings"], expected,
            "only the provider and model move"
        );
        assert_eq!(
            codex["providers"][0]["roles"],
            json!(["agent", "execution"])
        );
        assert_eq!(codex["providers"][1]["state"], "off");
        dispatch_wire_fixture(
            &node,
            &mut manager_session,
            "configure_provider",
            json!({"provider":"cursor","bot":true}),
        )
        .await?;
        node.shutdown().await;
        drop(node);
        let reopened = Runtime::reopen(&dir).await?;
        assert_eq!(
            serde_json::to_value(reopened.settings_snapshot())?,
            saved["settings"]
        );
        reopened.shutdown().await;
        drop(reopened);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn provider_keys_stay_in_the_private_file_and_one_call_chooses_what_providers_run()
    -> Result<()> {
        use crate::config::{self, Config};
        use crate::providers::Provider;
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("provider-keys-{}", uuid::Uuid::new_v4()));
        config::private_dir(&dir)?;
        let logs = dir.join("logs");
        config::private_dir(&logs)?;
        crate::logging::capture(&logs)?;
        let mut config = Config::local("127.0.0.1:4790".parse()?, vec![], false);
        config.providers.codex_app_server.socket = Some(dir.join("unavailable-codex.sock"));
        config.providers.execution = [Provider::Codex].into();
        initialize_node(&dir, &config, &LocalIdentity::generate())?;
        let node = Arc::new(Runtime::open(&dir).await?);
        let root = LocalIdentity::generate();
        let admin = LocalIdentity::generate();
        let client = LocalIdentity::generate();
        let mut state = NetworkState::new(Genesis::create(
            &root,
            Member::client(&admin, "admin", true)?,
            Member::node(&node.identity, "node")?,
        )?)?;
        state.append(GovernanceEvent::grant(
            &admin,
            &state.project()?,
            Member::client(&client, "browser", false)?,
        )?)?;
        let network = state.genesis.network_id.clone();
        node.install_membership(state).await?;
        let codex_key = "fixture-codex-secret-0123456789";
        let cursor_key = "fixture-cursor-secret-0123456789";
        let user_codex_home = dir.join("user-codex-home");
        config::private_dir(&user_codex_home)?;
        let node_codex_home = dir.join("providers/codex");
        std::fs::write(
            node_codex_home.join("config.toml"),
            "model_provider='fixture'\n[model_providers.fixture]\nenv_key='FIXTURE_PROVIDER_KEY'\n",
        )?;
        let set_codex = json!({"provider":"codex","connect_local":true,"bot":true,"bin":"/fixture/codex",
            "env":{"FIXTURE_CODEX_KEY":codex_key,"CODEX_HOME":user_codex_home}});
        let mut member = test_session(client.device_id()?);
        assert!(
            dispatch_wire_fixture(&node, &mut member, "configure_provider", set_codex.clone())
                .await
                .is_err(),
            "only the owner changes providers"
        );

        let mut owner = test_session(admin.device_id()?);
        let set_node = json!({"roots":[user_codex_home.canonicalize()?],"manager":null});
        let before_config = std::fs::read(dir.join("config.json"))?;
        let before_settings = serde_json::to_value(node.settings_snapshot())?;
        let before_providers = node.providers();
        for (method, params) in [
            ("configure_provider", set_codex.clone()),
            ("configure_node", set_node.clone()),
        ] {
            let active = node.manager_controls.lock().await;
            let mut queued = Box::pin(dispatch_wire_fixture(&node, &mut owner, method, params));
            assert!(futures_util::poll!(queued.as_mut()).is_pending());
            assert_eq!(std::fs::read(dir.join("config.json"))?, before_config);
            drop(queued);
            drop(active);
            assert_eq!(std::fs::read(dir.join("config.json"))?, before_config);
            assert_eq!(
                serde_json::to_value(node.settings_snapshot())?,
                before_settings
            );
            let providers = node.providers();
            assert_eq!(providers.switches, before_providers.switches);
            assert_eq!(providers.bins, before_providers.bins);
            assert!(providers.env == before_providers.env);
            assert!(
                !node
                    .pending_provider_launches
                    .load(std::sync::atomic::Ordering::SeqCst)
            );
        }
        let configured =
            dispatch_wire_fixture(&node, &mut owner, "configure_node", set_node.clone()).await?;
        assert_eq!(configured["settings"], set_node);
        assert_eq!(
            node.settings_snapshot().roots,
            vec![user_codex_home.canonicalize()?]
        );
        assert_eq!(Config::load(&dir)?.roots, node.settings_snapshot().roots);
        let saved =
            dispatch_wire_fixture(&node, &mut owner, "configure_provider", set_codex).await?;
        assert_eq!(
            Config::load(&dir)?.bins.get(&Provider::Codex),
            Some(&std::path::PathBuf::from("/fixture/codex"))
        );
        assert!(Config::load(&dir)?.provider_env == node.providers().env);
        let cursor = dispatch_wire_fixture(
            &node,
            &mut owner,
            "configure_provider",
            json!({"provider":"cursor","connect_local":true,"env":{"FIXTURE_CURSOR_KEY":cursor_key}}),
        )
        .await?;
        let read = dispatch_wire_fixture(&node, &mut owner, "node_settings", json!({})).await?;
        let private_env = std::fs::read(dir.join("config.json"))?;
        let private_env_modified = std::fs::metadata(dir.join("config.json"))?.modified()?;
        let repeated = dispatch_wire_fixture(
            &node,
            &mut owner,
            "configure_provider",
            json!({"provider":"cursor","connect_local":true}),
        )
        .await?;
        assert_eq!(repeated["providers"][1]["roles"], json!([]));
        assert!(std::fs::read(dir.join("config.json"))? == private_env);
        assert_eq!(
            std::fs::metadata(dir.join("config.json"))?.modified()?,
            private_env_modified
        );
        for reply in [&saved, &cursor, &read] {
            let text = reply.to_string();
            assert!(
                !text.contains(codex_key) && !text.contains(cursor_key),
                "{text}"
            );
        }
        assert_eq!(read["settings"]["manager"]["provider"], "codex");
        let codex = &read["providers"][0];
        assert_eq!(codex["provider"], "codex");
        assert_eq!(codex["roles"], json!(["agent", "execution"]));
        assert_eq!(codex["bin"], "/fixture/codex");
        assert_eq!(codex["home"], node_codex_home.to_string_lossy().as_ref());
        assert!(codex["env"].as_array().unwrap().contains(
            &json!({"name":"FIXTURE_CODEX_KEY","set":true,"inherited":false,"required":false})
        ));
        assert!(codex["env"].as_array().unwrap().contains(
            &json!({"name":"FIXTURE_PROVIDER_KEY","set":false,"inherited":false,"required":true})
        ));
        assert_eq!(
            (codex["state"].clone(), codex["issues"].clone()),
            (
                json!("needs_setup"),
                json!([{"code":"bin_missing","path":"/fixture/codex"},
                    {"code":"env_missing","name":"FIXTURE_PROVIDER_KEY"}])
            ),
            "spawn uses the Node-owned program and provider root"
        );
        assert_eq!(read["providers"][1]["env"][0]["set"], true);
        assert_eq!(
            (
                read["providers"][1]["state"].clone(),
                read["providers"][1]["issues"].clone()
            ),
            (json!("off"), json!([])),
            "Cursor runs nothing until a role is enabled"
        );
        assert_eq!(codex["app_server"]["mode"], "spawn");
        assert_eq!(read["providers"][1]["app_server"], Value::Null);
        let spawn = json!({"provider":"codex","app_server":{"mode":"spawn","socket":null}});
        let moved = dispatch_wire_fixture(&node, &mut owner, "configure_provider", spawn).await?;
        assert_eq!(moved["providers"][0]["app_server"]["mode"], "spawn");
        assert_eq!(
            moved["providers"][0]["issues"],
            json!([{"code":"bin_missing","path":"/fixture/codex"},
                {"code":"env_missing","name":"FIXTURE_PROVIDER_KEY"}])
        );
        assert_eq!(
            Config::load(&dir)?.providers.codex_app_server.mode,
            crate::providers::AppServerMode::Spawn
        );
        let cursor_server =
            json!({"provider":"cursor","app_server":{"mode":"spawn","socket":null}});
        assert!(
            dispatch_wire_fixture(&node, &mut owner, "configure_provider", cursor_server)
                .await
                .is_err()
        );

        let codex_env = node.provider_env(Provider::Codex);
        let cursor_env = node.provider_env(Provider::Cursor);
        assert_eq!(codex_env["FIXTURE_CODEX_KEY"], codex_key);
        assert!(!codex_env.contains_key("FIXTURE_CURSOR_KEY"));
        assert_eq!(cursor_env["FIXTURE_CURSOR_KEY"], cursor_key);
        assert!(!cursor_env.contains_key("FIXTURE_CODEX_KEY"));

        crate::logging::write(&crate::logging::Record {
            ts_ms: 1,
            level: crate::logging::Level::Warn,
            source: crate::logging::Source::Codex,
            event: "codex.app_server.stderr".into(),
            message: format!("Missing environment variable after {codex_key} and {cursor_key}"),
            conversation_id: None,
            work_id: None,
            trigger: None,
            thread_id: None,
            fields: Default::default(),
        });

        // The byte scan includes the live SQLite database, so release its Windows file locks
        // while leaving the provider environment and logged key-containing event unchanged.
        let retired_node = Arc::downgrade(&node);
        node.shutdown().await;
        drop(node);
        ensure!(
            retired_node.upgrade().is_none(),
            "provider-key scan Runtime remained alive after shutdown and drop"
        );
        let mut files = vec![dir.clone()];
        let mut checked = 0;
        while let Some(path) = files.pop() {
            if path.is_dir() {
                let entries = std::fs::read_dir(&path).with_context(|| {
                    format!(
                        "list {} while checking provider-key persistence",
                        path.display()
                    )
                })?;
                for entry in entries {
                    let entry = entry.with_context(|| {
                        format!(
                            "enumerate {} while checking provider-key persistence",
                            path.display()
                        )
                    })?;
                    files.push(entry.path());
                }
                continue;
            }
            if path.file_name() == Some(std::ffi::OsStr::new("config.json")) {
                continue;
            }
            let bytes = std::fs::read(&path).with_context(|| {
                format!(
                    "read {} while checking provider-key persistence",
                    path.display()
                )
            })?;
            for key in [codex_key, cursor_key] {
                assert!(
                    !bytes
                        .windows(key.len())
                        .any(|window| window == key.as_bytes()),
                    "{} holds a provider key",
                    path.display()
                );
            }
            checked += 1;
        }
        assert!(checked >= 3 && logs.join("node.log").is_file());
        vibeface_bridge::platform::privatefs::ensure_private(
            &dir.join("config.json"),
            "the saved private configuration",
        )?;
        let node = Arc::new(
            Runtime::reopen(&dir)
                .await
                .context("reopen provider-key test Node after its persistence scan")?,
        );

        for invalid in [
            json!({"provider":"unknown","execution":true}),
            json!({"provider":"codex","roles":["agent"]}),
            json!({"provider":"codex","enabled":false}),
            json!({"provider":"codex","env":{"VIBEFACE_DATA_DIR":"/elsewhere"}}),
            json!({"provider":"cursor","env":{"CURSOR_API_KEY":"synthetic-rejected-key"}}),
            json!({"provider":"cursor","env":{"CURSOR_AUTH_TOKEN":"synthetic-rejected-token"}}),
            json!({"provider":"cursor","env":{"AGENT_CLI_CREDENTIAL_STORE":"memory"}}),
            json!({"provider":"cursor","bin":"/fixture/cursor-sdk-bridge"}),
        ] {
            assert!(
                dispatch_wire_fixture(&node, &mut owner, "configure_provider", invalid)
                    .await
                    .is_err()
            );
        }
        let cursor_enabled = dispatch_wire_fixture(
            &node,
            &mut owner,
            "configure_provider",
            json!({"provider":"cursor","execution":true}),
        )
        .await?;
        assert_eq!(
            cursor_enabled["providers"][1]["roles"],
            json!(["execution"])
        );
        assert!(
            Config::load(&dir)?
                .providers
                .execution
                .contains(&Provider::Cursor)
        );
        let cursor_disabled = dispatch_wire_fixture(
            &node,
            &mut owner,
            "configure_provider",
            json!({"provider":"cursor","execution":false}),
        )
        .await?;
        assert_eq!(cursor_disabled["providers"][1]["roles"], json!([]));
        let off = dispatch_wire_fixture(
            &node,
            &mut owner,
            "configure_provider",
            json!({"provider":"codex","execution":false,"env":{"FIXTURE_CODEX_KEY":null}}),
        )
        .await?;
        assert_eq!(off["providers"][0]["roles"], json!(["agent"]));
        assert!(node.providers().switches.execution.is_empty());
        assert!(node.providers().codex_target(true) == crate::providers::CodexTarget::Off);
        assert!(
            off["providers"][0]["env"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["name"] != "FIXTURE_CODEX_KEY")
        );
        let nodes = node
            .rpc(
                Access::User {
                    network_id: network,
                    scope: crate::runtime::UserScope::Network,
                },
                crate::command::business_fixture(json!({"method":"nodes"})),
            )
            .await?;
        assert_eq!(nodes["nodes"][0]["capabilities"]["codex"]["enabled"], false);
        let moved = dispatch_wire_fixture(
            &node,
            &mut owner,
            "configure_provider",
            json!({"provider":"cursor","bot":true}),
        )
        .await?;
        assert_eq!(moved["settings"]["manager"]["provider"], "cursor");
        assert_eq!(moved["settings"]["manager"]["model"], "auto");
        assert_eq!(moved["providers"][0]["roles"], json!([]));
        assert_eq!(moved["providers"][0]["state"], "off");
        assert_eq!(moved["providers"][1]["roles"], json!(["agent"]));
        let unchanged = dispatch_wire_fixture(
            &node,
            &mut owner,
            "configure_provider",
            json!({"provider":"codex","bot":false}),
        )
        .await?;
        assert_eq!(
            unchanged["settings"]["manager"]["provider"], "cursor",
            "stopping the bot elsewhere leaves it running"
        );
        let stopped = dispatch_wire_fixture(
            &node,
            &mut owner,
            "configure_provider",
            json!({"provider":"cursor","bot":false}),
        )
        .await?;
        assert_eq!(stopped["settings"]["manager"], Value::Null);
        assert_eq!(stopped["readiness"]["manager"], Value::Null);
        assert_eq!(stopped["providers"][1]["state"], "off");
        let executing = dispatch_wire_fixture(
            &node,
            &mut owner,
            "configure_provider",
            json!({"provider":"cursor","execution":true}),
        )
        .await?;
        assert_eq!(
            executing["settings"]["manager"]["provider"], "cursor",
            "tasks reach a device through its bot, so executing them starts one"
        );
        assert_eq!(
            executing["providers"][1]["roles"],
            json!(["agent", "execution"])
        );
        dispatch_wire_fixture(
            &node,
            &mut owner,
            "configure_provider",
            json!({"provider":"cursor","bot":false,"execution":false}),
        )
        .await?;

        let retired_node = Arc::downgrade(&node);
        node.shutdown().await;
        drop(node);
        ensure!(
            retired_node.upgrade().is_none(),
            "provider-key test Runtime remained alive after shutdown and drop"
        );
        let reopened = Runtime::reopen(&dir)
            .await
            .context("reopen provider-key test Node after dropping the prior Runtime")?;
        let providers = reopened.providers();
        assert!(reopened.manager().is_none());
        assert!(providers.switches.execution.is_empty());
        assert_eq!(
            providers.bin(Provider::Codex),
            std::path::PathBuf::from("/fixture/codex")
        );
        assert_eq!(
            reopened.provider_env(Provider::Cursor)["FIXTURE_CURSOR_KEY"],
            cursor_key
        );
        reopened.shutdown().await;
        drop(reopened);
        crate::logging::close_capture(&logs).context("close provider-key test log handle")?;

        std::fs::remove_dir_all(&dir)
            .with_context(|| format!("remove provider-key test directory {}", dir.display()))?;
        Ok(())
    }

    #[tokio::test]
    async fn only_a_local_page_of_a_removed_node_can_rejoin() -> Result<()> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("rejoin-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let mut config = crate::config::Config::local("127.0.0.1:4791".parse()?, vec![], false);
        config.local_listen = "127.0.0.1:4792".parse()?;
        initialize_node(&dir, &config, &LocalIdentity::generate())?;
        let node = Arc::new(Runtime::open(&dir).await?);
        let result = async {
            let (root, admin, browser) = (
                LocalIdentity::generate(),
                LocalIdentity::generate(),
                LocalIdentity::generate(),
            );
            let mut state = NetworkState::new(Genesis::create(
                &root,
                Member::client(&admin, "admin", true)?,
                Member::node(&node.identity, "node")?,
            )?)?;
            let network = state.genesis.network_id.clone();
            let node_id = node.identity.device_id()?;
            node.install_membership(state.clone()).await?;
            node.local_access
                .publish_listener("http://127.0.0.1:4792".into(), node_id.clone())?;
            let token = node
                .local_access
                .issue_from_local_setup(&node_id, &network)?;
            let cookie =
                node.local_access
                    .exchange(&token, &node_id, &network, &browser.device_id()?)?;
            let mut local = test_session(browser.device_id()?);
            local.cookie = Some(cookie);
            let mut remote_manager = test_session(admin.device_id()?);
            assert!(
                dispatch_wire_fixture(&node, &mut local, "rejoin", json!({}))
                    .await
                    .is_err(),
                "a Node that is still a member keeps its data"
            );
            state.append(GovernanceEvent::revoke(
                &admin,
                &state.project()?,
                Revocation::new(&node_id, None)?,
            )?)?;
            node.install_membership(state).await?;
            assert!(
                dispatch_wire_fixture(&node, &mut remote_manager, "rejoin", json!({}))
                    .await
                    .is_err(),
                "a browser that is not at this computer cannot start it over"
            );
            assert_eq!(
                dispatch_wire_fixture(&node, &mut local, "rejoin", json!({})).await?,
                json!({"restarting":true})
            );
            tokio::time::timeout(Duration::from_secs(5), node.rejoin_requested()).await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        node.shutdown().await;
        drop(node);
        std::fs::remove_dir_all(dir)?;
        result
    }

    #[tokio::test]
    async fn terminal_join_lifecycle_keeps_ownership_and_never_starts_a_join() -> Result<()> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("terminal-join-lifecycle-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        initialize_node(
            &dir,
            &crate::config::Config::local("127.0.0.1:0".parse()?, vec![], false),
            &LocalIdentity::generate(),
        )?;
        let node = Arc::new(Runtime::open(&dir).await?);
        let result = async {
            for method in ["node_join_status", "node_join_cancel"] {
                assert!(operator_wire_call(&node, method, json!({})).await.is_err());
            }
            assert!(node.node_join.lock().unwrap().is_none());
            let invalid_link = json!({"link":"invalid fixture ticket"});
            let operator_error = operator_wire_call(&node, "node_join_check", invalid_link.clone())
                .await
                .unwrap_err();
            assert_eq!(
                operator_error.to_string(),
                "an invite link is vibeface://join/vibeface1…"
            );
            let mut page = test_session(LocalIdentity::generate().device_id()?);
            let page_error =
                dispatch_wire_fixture(&node, &mut page, "node_join_check", invalid_link)
                    .await
                    .unwrap_err();
            assert_eq!(page_error.to_string(), "capability is required");

            let cancel = Arc::new(tokio::sync::Notify::new());
            let (task, _registration) = futures_util::future::AbortHandle::new_pair();
            *node.node_join.lock().unwrap() = Some(NodeJoinTask {
                link: "fixture".into(),
                owner: JoinOwner::Terminal,
                status: NodeJoin::Waiting,
                task,
                cancel: cancel.clone(),
            });
            assert_eq!(
                operator_wire_call(&node, "node_join_status", json!({})).await?,
                json!({"status":"waiting"})
            );
            assert!(
                dispatch_wire_fixture(&node, &mut page, "node_join_status", json!({}))
                    .await
                    .is_err()
            );
            assert!(
                dispatch_wire_fixture(
                    &node,
                    &mut page,
                    "node_join_cancel",
                    json!({"capability":"page"})
                )
                .await
                .is_err()
            );
            assert_eq!(
                operator_wire_call(&node, "node_join_cancel", json!({})).await?,
                json!({"status":"waiting"}),
                "cancellation reports the current state until the join task confirms it"
            );
            tokio::time::timeout(Duration::from_secs(1), cancel.notified()).await?;
            node.node_join.lock().unwrap().as_mut().unwrap().status = NodeJoin::Joined;
            assert_eq!(
                operator_wire_call(&node, "node_join_cancel", json!({})).await?,
                json!({"status":"joined"})
            );
            node.node_join.lock().unwrap().as_mut().unwrap().status = NodeJoin::Failed {
                reason: "fixture failure".into(),
            };
            for _ in 0..2 {
                assert_eq!(
                    operator_wire_call(&node, "node_join_status", json!({})).await?,
                    json!({"status":"failed","reason":"fixture failure"})
                );
            }
            node.node_join.lock().unwrap().as_mut().unwrap().owner = JoinOwner::Page("page".into());
            for method in ["node_join_status", "node_join_cancel"] {
                assert!(operator_wire_call(&node, method, json!({})).await.is_err());
            }
            assert!(
                dispatch_wire_fixture(
                    &node,
                    &mut page,
                    "node_join_cancel",
                    json!({"capability":"page"})
                )
                .await
                .is_ok()
            );
            assert!(
                !dir.join("join.json").exists(),
                "status and cancel never submit a join"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        node.shutdown().await;
        drop(node);
        std::fs::remove_dir_all(dir)?;
        result
    }

    #[tokio::test]
    async fn the_local_page_cancels_a_waiting_join_but_not_an_approved_one() -> Result<()> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("node-join-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let mut configuration =
            crate::config::Config::local("127.0.0.1:4793".parse()?, vec![], false);
        // A relay nobody answers on keeps the join waiting.
        configuration.network.relays = vec![net::Relay {
            url: "http://127.0.0.1:9".into(),
            token: None,
        }];
        initialize_node(&dir, &configuration, &LocalIdentity::generate())?;
        let capability =
            crate::store::Store::open(dir.join("node.sqlite3"))?.bootstrap_capability()?;
        let node = Arc::new(Runtime::open(&dir).await?);
        let result = async {
            let ticket = Ticket::new(entry_only(&LocalIdentity::generate().device_id()?), [7; 32])?;
            let params = json!({
                "capability": capability.capability,
                "link": format!("vibeface://join/{}", ticket.encode()?),
                "name": "工作室 Mac",
            });
            let mut page = test_session(LocalIdentity::generate().device_id()?);
            let status = |value: Value| value["status"].as_str().unwrap_or_default().to_owned();
            assert_eq!(
                status(dispatch_wire_fixture(&node, &mut page, "node_join", params.clone()).await?),
                "waiting"
            );
            for _ in 0..50 {
                if dir.join("join.json").exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(
                dir.join("join.json").exists(),
                "the join committed to a nonce"
            );
            assert!(
                dispatch_wire_fixture(
                    &node,
                    &mut page,
                    "node_join_cancel",
                    json!({"capability": "0".repeat(64)})
                )
                .await
                .is_err(),
                "only the page that started the join can cancel it"
            );
            assert_eq!(
                status(
                    dispatch_wire_fixture(
                        &node,
                        &mut page,
                        "node_join_cancel",
                        json!({"capability": capability.capability})
                    )
                    .await?
                ),
                "waiting"
            );
            let mut seen = String::new();
            for _ in 0..50 {
                seen = status(
                    dispatch_wire_fixture(&node, &mut page, "node_join", params.clone()).await?,
                );
                if seen != "waiting" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(
                seen, "cancelled",
                "cancel ends the wait on the Node, not just the page"
            );
            assert!(
                !dir.join("join.json").exists(),
                "a cancelled join leaves no commitment"
            );

            dispatch_wire_fixture(&node, &mut page, "node_join", params.clone()).await?;
            node.node_join
                .lock()
                .map_err(|_| anyhow!("poisoned"))?
                .as_mut()
                .context("slot")?
                .status = NodeJoin::Joined;
            assert_eq!(
                status(
                    dispatch_wire_fixture(
                        &node,
                        &mut page,
                        "node_join_cancel",
                        json!({"capability": capability.capability})
                    )
                    .await?
                ),
                "joined",
                "an approved join is not reported as cancelled"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        node.shutdown().await;
        drop(node);
        std::fs::remove_dir_all(dir)?;
        result
    }

    #[tokio::test]
    async fn concurrent_node_joins_preserve_the_first_owner_and_request() -> Result<()> {
        use iroh::protocol::{AcceptError, ProtocolHandler, Router};

        #[derive(Debug)]
        struct HeldJoin {
            observed: Arc<tokio::sync::Notify>,
            done: tokio::sync::watch::Receiver<bool>,
        }
        impl ProtocolHandler for HeldJoin {
            async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
                let observed = self.observed.clone();
                let done = self.done.clone();
                net::serve_streams(connection, move |request: Value| {
                    let observed = observed.clone();
                    let mut done = done.clone();
                    async move {
                        ensure!(request["method"] == "join", "expected the fixture join");
                        observed.notify_one();
                        done.wait_for(|released| *released).await?;
                        Ok(json!({"error":"fixture entry released"}))
                    }
                })
                .await;
                Ok(())
            }
        }

        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("node-join-concurrent-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let mut configuration =
            crate::config::Config::local("127.0.0.1:4795".parse()?, vec![], false);
        configuration.network.mesh.enabled = false;
        initialize_node(&dir, &configuration, &LocalIdentity::generate())?;
        let capability =
            crate::store::Store::open(dir.join("node.sqlite3"))?.bootstrap_capability()?;
        let node = Arc::new(Runtime::open(&dir).await?);
        let entry = Net::bind(
            &LocalIdentity::generate().secret_key_hex,
            &NetworkConfig {
                bind: Some("127.0.0.1:0".parse()?),
                ..Default::default()
            },
            0,
            vec![],
        )
        .await?;
        let join_observed = Arc::new(tokio::sync::Notify::new());
        let (finish_entry, done) = tokio::sync::watch::channel(false);
        let router = Router::builder(entry.endpoint.clone())
            .accept(
                net::JOIN,
                HeldJoin {
                    observed: join_observed.clone(),
                    done,
                },
            )
            .spawn();
        let result = async {
            let link = Ticket::new(entry.share_link()?, [7; 32])?.encode()?;
            for owner in [JoinOwner::Terminal, JoinOwner::Page(capability.capability)] {
                let (entered, running) = tokio::sync::oneshot::channel();
                let (release, held) = std::sync::mpsc::channel();
                let holding_node = node.clone();
                let holder = tokio::spawn(async move {
                    holding_node
                        .store
                        .call("hold_concurrent_node_join", move |_| {
                            let _ = entered.send(());
                            held.recv()?;
                            Ok(())
                        })
                        .await
                });
                running.await?;
                let mut first =
                    std::pin::pin!(start_node_join(&node, &link, "first", JoinOwner::Terminal,));
                let mut second =
                    std::pin::pin!(start_node_join(&node, &link, "second", owner.clone(),));
                assert!(futures_util::poll!(&mut first).is_pending());
                assert!(futures_util::poll!(&mut second).is_pending());
                release.send(())?;
                assert_eq!(first.await?, NodeJoin::Waiting);
                tokio::time::timeout(Duration::from_secs(5), join_observed.notified()).await?;
                let pending = std::fs::read(dir.join("join.json"))?;
                let task = node
                    .node_join
                    .lock()
                    .unwrap()
                    .as_ref()
                    .context("join")?
                    .task
                    .clone();
                let reply = second.await;
                if owner == JoinOwner::Terminal {
                    assert_eq!(reply?, NodeJoin::Waiting);
                } else {
                    assert!(reply.unwrap_err().to_string().contains("another join"));
                }
                assert!(
                    !task.is_aborted(),
                    "a concurrent request must preserve the first join"
                );
                assert!(
                    std::fs::read(dir.join("join.json"))? == pending,
                    "a concurrent request must preserve the original commitment"
                );
                let current = node.node_join.lock().unwrap().take().context("join")?;
                assert!(current.owner == JoinOwner::Terminal);
                current.task.abort();
                holder.await??;
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let _ = finish_entry.send(true);
        node.shutdown().await;
        router.shutdown().await?;
        entry.close().await;
        drop(node);
        std::fs::remove_dir_all(dir)?;
        result
    }

    #[tokio::test]
    async fn a_failed_page_join_keeps_its_commitment_so_asking_again_resumes_it() -> Result<()> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("node-join-failed-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        initialize_node(
            &dir,
            &crate::config::Config::local("127.0.0.1:4795".parse()?, vec![], false),
            &LocalIdentity::generate(),
        )?;
        let capability =
            crate::store::Store::open(dir.join("node.sqlite3"))?.bootstrap_capability()?;
        let node = Arc::new(Runtime::open(&dir).await?);
        let result = async {
            // No address and no discovery: the join fails after it committed, before reaching anyone.
            let link = |secret: u8| -> Result<String> {
                let ticket = Ticket::new(entry_only(&LocalIdentity::generate().device_id()?), [secret; 32])?;
                Ok(format!("vibeface://join/{}", ticket.encode()?))
            };
            let params = |link: &str| json!({"capability": capability.capability, "link": link, "name": "工作室 Mac"});
            let mut page = test_session(LocalIdentity::generate().device_id()?);
            let nonce = || -> Result<String> {
                let pending: Value = serde_json::from_slice(&std::fs::read(dir.join("join.json"))?)?;
                Ok(pending["nonce"].as_str().unwrap_or_default().to_owned())
            };
            let mut node_join = async |link: &str| -> Result<Value> {
                for _ in 0..100 {
                    let reply = dispatch_wire_fixture(&node, &mut page, "node_join", params(link)).await?;
                    if reply["status"] == "failed" {
                        return Ok(reply);
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                bail!("the join never failed")
            };
            let first = link(7)?;
            let failed = node_join(&first).await?;
            assert!(
                failed["reason"].as_str().is_some_and(|reason| !reason.is_empty()),
                "a failure says why: {failed}"
            );
            let sent = nonce()?;
            node_join(&first).await?;
            assert_eq!(
                nonce()?,
                sent,
                "asking again with the same link resumes the request the entry may hold"
            );
            node_join(&link(8)?).await?;
            assert_ne!(nonce()?, sent, "a new link drops the old commitment");
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop(node);
        std::fs::remove_dir_all(dir)?;
        result
    }

    #[tokio::test]
    async fn local_browser_access_requires_a_launcher_and_preserves_membership_permissions()
    -> Result<()> {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;

        async fn connect_local(
            origin: &str,
            target: &str,
            cookie: &str,
            identity: &LocalIdentity,
        ) -> Result<FrameClient> {
            let endpoint = origin.replace("http://", "ws://") + "/api/local/ws";
            let mut request = endpoint.into_client_request()?;
            request.headers_mut().insert("cookie", cookie.parse()?);
            let (socket, _) = tokio_tungstenite::connect_async(request).await?;
            FrameClient::from_socket(ClientSocket::Client(Box::new(socket)), identity, target).await
        }

        async fn browser_node(
            dir: &std::path::Path,
            manager: &LocalIdentity,
        ) -> Result<(Arc<Runtime>, LocalIdentity)> {
            crate::config::private_dir(dir)?;
            let reservation = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let local = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let mut config = crate::config::Config::local(reservation.local_addr()?, vec![], false);
            config.local_listen = local.local_addr()?;
            drop((reservation, local));
            initialize_node(dir, &config, &LocalIdentity::generate())?;
            let node = Arc::new(Runtime::open(dir).await?);
            let root = LocalIdentity::generate();
            node.install_membership(NetworkState::new(Genesis::create(
                &root,
                Member::client(manager, "management browser", true)?,
                Member::node(&node.identity, "local device")?,
            )?)?)
            .await?;
            Ok((node, root))
        }

        let dir =
            std::env::temp_dir().join(format!("vibeface-local-browser-{}", uuid::Uuid::new_v4()));
        let manager = LocalIdentity::generate();
        let browser = LocalIdentity::generate();
        let (node, root) = browser_node(&dir, &manager).await?;
        let listen = node.config.listen;
        let serving = node.clone();
        let server = tokio::spawn(async move { crate::api::serve(serving, None).await });
        let mut second_server = None;
        let result: Result<()> = async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while !dir.join("local-access.json").exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
            }).await?;
            let launcher: crate::local_access::Launcher = serde_json::from_slice(&std::fs::read(dir.join("local-access.json"))?)?;
            let http = reqwest::Client::builder().timeout(Duration::from_secs(5)).build()?;
            assert_eq!(http.get(format!("http://{listen}/api/local/info")).header("Forwarded", "for=127.0.0.1;host=localhost").send().await?.status(), 404);
            let info: Value = http.get(format!("{}/api/local/info", launcher.origin)).send().await?.error_for_status()?.json().await?;
            assert_eq!(info["has_session"], false);
            let denied = http.post(format!("{}/api/local/launch", launcher.origin)).header("Origin", &launcher.origin).header("X-Forwarded-For", "127.0.0.1").json(&json!({})).send().await?;
            assert_eq!(denied.status(), 401);
            assert!(!denied.headers().contains_key("set-cookie"));
            assert_eq!(http.get(format!("{}/api/local/ws", launcher.origin)).header("Connection", "Upgrade").header("Upgrade", "websocket").header("Sec-WebSocket-Version", "13").header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==").send().await?.status(), 401);

            let mut cookies = vec![];
            for identity in [&browser, &manager] {
                let launch: Value = http.post(format!("{}/api/local/launch", launcher.origin)).bearer_auth(&launcher.capability).json(&json!({})).send().await?.error_for_status()?.json().await?;
                let input = json!({"token":launch["token"],"node_id":launcher.node_id,"device_id":identity.device_id()?});
                let exchanged = http.post(format!("{}/api/local/exchange", launcher.origin)).header("Origin", &launcher.origin).json(&input).send().await?.error_for_status()?;
                let cookie = exchanged.headers().get("set-cookie").context("session cookie missing")?.to_str()?;
                assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict") && cookie.contains("Path=/api/local"));
                cookies.push(cookie.split(';').next().context("session cookie missing")?.to_owned());
                assert_eq!(http.post(format!("{}/api/local/exchange", launcher.origin)).header("Origin", &launcher.origin).json(&input).send().await?.status(), 401);
            }
            let second_dir = dir.join("second");
            let (second, _) = browser_node(&second_dir, &manager).await?;
            second_server = Some(tokio::spawn(async move { crate::api::serve(second, None).await }));
            tokio::time::timeout(Duration::from_secs(5), async {
                while !second_dir.join("local-access.json").exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
            }).await?;
            let second_launcher: crate::local_access::Launcher = serde_json::from_slice(&std::fs::read(second_dir.join("local-access.json"))?)?;
            let first_origin = reqwest::Url::parse(&launcher.origin)?;
            let second_origin = reqwest::Url::parse(&second_launcher.origin)?;
            assert_eq!(first_origin.host_str(), Some("127.0.0.1"));
            assert_eq!(second_origin.host_str(), first_origin.host_str());
            assert_ne!(second_origin.port(), first_origin.port());
            let launch: Value = http.post(format!("{}/api/local/launch", second_launcher.origin)).bearer_auth(&second_launcher.capability).json(&json!({})).send().await?.error_for_status()?.json().await?;
            let input = json!({"token":launch["token"],"node_id":second_launcher.node_id,"device_id":browser.device_id()?});
            let exchanged = http.post(format!("{}/api/local/exchange", second_launcher.origin)).header("Origin", &second_launcher.origin).json(&input).send().await?.error_for_status()?;
            let second_cookie = exchanged.headers().get("set-cookie").context("second session cookie missing")?.to_str()?;
            assert!(second_cookie.contains("HttpOnly") && second_cookie.contains("SameSite=Strict") && second_cookie.contains("Path=/api/local"));
            let second_cookie = second_cookie.split(';').next().context("second session cookie missing")?;
            let mut jar = std::collections::BTreeMap::new();
            for cookie in [cookies[0].as_str(), second_cookie] {
                let (name, value) = cookie.split_once('=').context("invalid session cookie")?;
                jar.insert(name, value);
            }
            assert_eq!(jar.len(), 2, "same-host Nodes must retain separate cookies");
            let shared_cookies = jar.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join("; ");
            for origin in [&launcher.origin, &second_launcher.origin] {
                let info: Value = http.get(format!("{origin}/api/local/info")).header("Cookie", &shared_cookies).send().await?.error_for_status()?.json().await?;
                assert_eq!(info["has_session"], true);
                assert_eq!(info["device_id"], browser.device_id()?);
            }
            let (first_name, _) = cookies[0].split_once('=').context("invalid session cookie")?;
            let (_, second_value) = second_cookie.split_once('=').context("invalid second session cookie")?;
            let wrong_node_cookie = format!("{first_name}={second_value}");
            let info: Value = http.get(format!("{}/api/local/info", launcher.origin)).header("Cookie", &wrong_node_cookie).send().await?.error_for_status()?.json().await?;
            assert_eq!(info["has_session"], false);
            assert_eq!(http.get(format!("{}/api/local/ws", launcher.origin)).header("Cookie", &wrong_node_cookie).header("Connection", "Upgrade").header("Upgrade", "websocket").header("Sec-WebSocket-Version", "13").header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==").send().await?.status(), 401);
            let mut second_local = connect_local(&second_launcher.origin, &second_launcher.node_id, &shared_cookies, &browser).await?;
            assert_eq!(second_local.call("authenticate", json!({})).await?["principal"]["source"], "local_session");
            let mut local = connect_local(&launcher.origin, &launcher.node_id, &shared_cookies, &browser).await?;
            let auth = local.call("authenticate", json!({})).await?;
            let nodes = local.call("rpc", json!({"method":"nodes"})).await?;
            assert_eq!(nodes["session_path"]["kind"], "local");
            assert!(nodes["session_path"]["checked_at_ms"].is_i64());
            assert_eq!(auth["principal"]["source"], "local_session");
            assert_eq!(auth["principal"]["can_manage"], false);
            assert!(!auth["view"]["members"].as_array().context("members missing")?.iter().any(|member| member["device_id"] == browser.device_id().unwrap()));
            assert!(local.call("join_status", json!({})).await.is_err());
            let local_project = dir.join("local-project");
            crate::config::private_dir(&local_project)?;
            let settings = local.call("node_settings", json!({})).await?;
            assert_eq!(settings["settings"]["manager"], Value::Null);
            let saved = local.call("configure_node", json!({"roots":[local_project],"manager":null})).await?;
            assert_eq!(saved["settings"]["roots"], json!([local_project.canonicalize()?]));
            assert_eq!(local.call("authenticate", json!({})).await?["principal"]["can_manage"], false);
            let before = std::fs::read(dir.join("config.json"))?;
            assert!(node.configure_node(node.settings_snapshot(), &browser.device_id()?, Some(&"0".repeat(64))).await.is_err());
            assert_eq!(std::fs::read(dir.join("config.json"))?, before);
            let conversation = uuid::Uuid::new_v4().to_string();
            let network = node.membership_state().await?.genesis.network_id;
            let owner = browser.attest(&network, &conversation, crate::model::EventBody::ConversationOwner {
                scheduler_node: node.identity.device_id()?, epoch: 1, attestation: None, cause: None })?;
            let created = local.call("rpc", json!({"method":"create_conversation","conversation_id":conversation,"title":"Local browser",
                "scheduler_node":node.identity.device_id()?,"owner_attestation":owner.attestation()})).await;
            assert!(created.is_err(), "a local session's key is not a member's signature");
            let conversations = local.call("rpc", json!({"method":"conversations"})).await?;
            assert!(conversations["conversations"].is_array());
            let mut wrong_key = connect_local(&launcher.origin, &launcher.node_id, &cookies[0], &LocalIdentity::generate()).await?;
            assert!(wrong_key.call("authenticate", json!({})).await.is_err());
            let mut signed = connect_local(&launcher.origin, &launcher.node_id, &cookies[1], &manager).await?;
            let auth = signed.call("authenticate", json!({})).await?;
            assert_eq!(auth["principal"]["source"], "membership");
            assert_eq!(auth["principal"]["can_manage"], true);
            let cookie = cookies[0].split_once('=').context("local cookie missing")?.1;
            let browser_id = browser.device_id()?;
            let mut local_session = test_session(browser_id.clone());
            local_session.cookie = Some(cookie.into());
            let save = node.config_save.lock().await;
            let mut queued_disable = Box::pin(dispatch_wire_fixture(&node, &mut local_session, "local_access", json!({"enabled":false})));
            assert!(futures_util::poll!(queued_disable.as_mut()).is_pending());
            node.local_access.set_enabled(false)?;
            let after_close = std::fs::read(dir.join("config.json"))?;
            drop(save);
            assert!(queued_disable.await.is_err());
            assert_eq!(std::fs::read(dir.join("config.json"))?, after_close);
            assert!(!crate::config::Config::load(&dir)?.local_auto_access);
            let before = std::fs::read(dir.join("config.json"))?;
            assert!(node.configure_node(node.settings_snapshot(), &browser.device_id()?, Some(cookie)).await.is_err());
            assert_eq!(std::fs::read(dir.join("config.json"))?, before);
            assert!(local.call("rpc", json!({"method":"conversations"})).await.is_err());
            assert_eq!(second_local.call("authenticate", json!({})).await?["principal"]["source"], "local_session");
            assert_eq!(signed.call("authenticate", json!({})).await?["principal"]["can_manage"], true);
            signed.call("local_access", json!({"enabled":true})).await?;
            assert_eq!(http.get(format!("{}/api/local/ws", launcher.origin)).header("Cookie", &cookies[0]).header("Connection", "Upgrade").header("Upgrade", "websocket").header("Sec-WebSocket-Version", "13").header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==").send().await?.status(), 401);
            node.local_access.set_enabled(false)?;
            let mut manager_session = test_session(manager.device_id()?);
            let save = node.config_save.lock().await;
            let mut queued_enable = Box::pin(dispatch_wire_fixture(&node, &mut manager_session, "local_access", json!({"enabled":true})));
            assert!(futures_util::poll!(queued_enable.as_mut()).is_pending());
            let replacement_manager = LocalIdentity::generate();
            let mut state = node.membership_state().await?;
            let checkpoint = RootCheckpoint::recovery(&state, &root, &LocalIdentity::generate().device_id()?, vec![
                Member::node(&node.identity, "local device")?,
                Member::client(&replacement_manager, "replacement manager", true)?,
            ], vec![], 0)?;
            state.recover(checkpoint)?;
            node.install_membership(state).await?;
            let after_recovery = std::fs::read(dir.join("config.json"))?;
            drop(save);
            assert!(queued_enable.await.is_err());
            assert_eq!(std::fs::read(dir.join("config.json"))?, after_recovery);
            assert!(!node.local_access.enabled());
            node.local_access.set_enabled(true)?;
            let mut state = node.membership_state().await?;
            let node_id = node.identity.device_id()?;
            let token = node.local_access.issue_from_local_setup(&node_id, &state.genesis.network_id)?;
            let cookie = node.local_access.exchange(&token, &node_id, &state.genesis.network_id, &browser_id)?;
            let mut settings = node.settings_snapshot();
            settings.roots.clear();
            let save = node.config_save.lock().await;
            let mut queued_settings = Box::pin(node.configure_node(settings, &browser_id, Some(&cookie)));
            assert!(futures_util::poll!(queued_settings.as_mut()).is_pending());
            state.append(GovernanceEvent::revoke(&replacement_manager, &state.project()?, Revocation::new(&node_id, None)?)?)?;
            node.install_membership(state.clone()).await?;
            assert!(node.local_access.session(&cookie, &node_id, &state.genesis.network_id).is_ok());
            let after_revoke = std::fs::read(dir.join("config.json"))?;
            drop(save);
            assert!(queued_settings.await.is_err());
            assert_eq!(std::fs::read(dir.join("config.json"))?, after_revoke);
            assert_eq!(node.settings_snapshot().roots, vec![local_project.canonicalize()?]);
            Ok(())
        }.await;
        server.abort();
        let _ = server.await;
        if let Some(server) = second_server {
            server.abort();
            let _ = server.await;
        }
        drop(node);
        std::fs::remove_dir_all(&dir)?;
        result
    }

    #[test]
    fn recovery_status_returns_the_latest_stopped_checkpoint_for_this_client() -> Result<()> {
        let (root, manager, node, recovering) = (
            LocalIdentity::generate(),
            LocalIdentity::generate(),
            LocalIdentity::generate(),
            LocalIdentity::generate(),
        );
        let mut state = NetworkState::new(Genesis::create(
            &root,
            Member::client(&manager, "manager", true)?,
            Member::node(&node, "node")?,
        )?)?;
        let now = crate::clock::now_ms_u64() - 100;
        let mut latest = String::new();
        for at_ms in [now, now + 1] {
            let mut members = state.genesis.members();
            members.push(Member::client(&recovering, "recovering", true)?);
            let checkpoint = RootCheckpoint::recovery(
                &state,
                &root,
                &LocalIdentity::generate().device_id()?,
                members,
                vec![],
                at_ms,
            )?;
            latest = checkpoint.hash()?;
            state.recover_at(checkpoint, at_ms)?;
            let veto = GovernanceEvent::unsigned(
                &state.project_at(at_ms)?,
                &manager.device_id()?,
                GovernanceAction::Veto {
                    checkpoint: latest.clone(),
                    at_ms,
                },
            )?
            .sign(&manager)?;
            state.append(veto)?;
        }
        let view = state.project_at(now + 2)?;
        assert_eq!(view.stopped.len(), 2);
        assert_eq!(
            recovery_status(&state, &view, &recovering.device_id()?)?,
            json!({"status":"stopped","checkpoint_hash":latest})
        );
        Ok(())
    }

    #[tokio::test]
    async fn approve_recovery_accepts_a_near_due_checkpoint_and_is_idempotent() -> Result<()> {
        use crate::config::{self, Config};

        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("approve-recovery-{}", uuid::Uuid::new_v4()));
        config::private_dir(&dir)?;
        let mut config = Config::local("127.0.0.1:0".parse()?, vec![], false);
        config.providers.codex_app_server.socket = Some(dir.join("unavailable-codex.sock"));
        initialize_node(&dir, &config, &LocalIdentity::generate())?;

        let node = Arc::new(Runtime::open(&dir).await?);
        let (root, manager) = (LocalIdentity::generate(), LocalIdentity::generate());
        let mut state = NetworkState::new(Genesis::create(
            &root,
            Member::client(&manager, "manager", true)?,
            Member::node(&node.identity, "node")?,
        )?)?;
        let now = crate::clock::now_ms_u64();
        let checkpoint = RootCheckpoint::recovery(
            &state,
            &root,
            &LocalIdentity::generate().device_id()?,
            state.genesis.members(),
            vec![],
            now - vibeface_secure::membership::RECOVERY_DELAY_MS + 60_000,
        )?;
        state.recover_at(checkpoint.clone(), now)?;
        node.install_membership(state.clone()).await?;

        let mut session = test_session(manager.device_id()?);
        let view = state.project_at(now)?.clone();
        let approval_at = now - RECOVERY_SKEW_MS / 2;
        let event = GovernanceEvent::unsigned(
            &view,
            &manager.device_id()?,
            GovernanceAction::Approve {
                checkpoint: checkpoint.hash()?,
                at_ms: approval_at,
            },
        )?
        .sign(&manager)?;
        for (action, expected_error) in [
            (
                GovernanceAction::Approve {
                    checkpoint: "0".repeat(64),
                    at_ms: approval_at,
                },
                NO_RECOVERY_WAITING,
            ),
            (
                GovernanceAction::Approve {
                    checkpoint: checkpoint.hash()?,
                    at_ms: now + 30_000,
                },
                "this device's clock is too far from this Node's clock",
            ),
            (
                GovernanceAction::Approve {
                    checkpoint: checkpoint.hash()?,
                    at_ms: now - RECOVERY_SKEW_MS - RECOVERY_SKEW_MS / 2,
                },
                "this device's clock is too far from this Node's clock",
            ),
        ] {
            let mut invalid = event.clone();
            invalid.action = action;
            let invalid = invalid.sign(&manager)?;
            assert_eq!(
                dispatch_wire_fixture(
                    &node,
                    &mut session,
                    "approve_recovery",
                    json!({"event":invalid})
                )
                .await
                .unwrap_err()
                .to_string(),
                expected_error
            );
            assert_eq!(node.membership_state().await?.events.len(), 0);
            assert_eq!(node.membership_state().await?.project()?.epoch, 1);
        }
        let mut stranger = test_session(LocalIdentity::generate().device_id()?);
        assert!(
            dispatch_wire_fixture(
                &node,
                &mut stranger,
                "approve_recovery",
                json!({"event":event})
            )
            .await
            .is_err()
        );
        let first = dispatch_wire_fixture(
            &node,
            &mut session,
            "approve_recovery",
            json!({"event":event}),
        )
        .await?;
        assert_eq!(first["view"]["epoch"], 2);
        assert!(first["view"]["pending"].is_null());
        let approved: NetworkState = serde_json::from_value(first["state"].clone())?;
        assert_eq!(approved.project_at(approval_at - 1)?.epoch, 1);
        assert_eq!(approved.project_at(approval_at)?.epoch, 2);
        let events = node.membership_state().await?.events;
        assert_eq!(events.len(), 1);

        let second = dispatch_wire_fixture(
            &node,
            &mut session,
            "approve_recovery",
            json!({"event":events[0]}),
        )
        .await?;
        assert_eq!(second["view"], first["view"]);
        assert_eq!(node.membership_state().await?.events.len(), 1);
        drop(node);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn identity_rpcs_admit_exactly_the_confirmed_device_over_the_gateway() -> Result<()> {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        use vibeface_secure::join::{INVITE_DOMAIN, invite_hash};

        const PREVIOUS_RECOVERY_SINCE_MS: i64 = 1;

        async fn set_old_recovery_date(node: &Runtime) -> Result<()> {
            let recovery_key = node.membership_state().await?.project()?.recovery_key;
            node.store
                .call("identity_fixture.old_recovery_date", move |store| {
                    assert!(store.recovery_since_ms(&recovery_key)?.is_some());
                    let changed = store.connection.execute(
                        "UPDATE identity_meta SET value=? WHERE key='recovery_since'",
                        [format!("{recovery_key}:{PREVIOUS_RECOVERY_SINCE_MS}")],
                    )?;
                    assert_eq!(changed, 1);
                    assert_eq!(
                        store.recovery_since_ms(&recovery_key)?,
                        Some(PREVIOUS_RECOVERY_SINCE_MS)
                    );
                    Ok(())
                })
                .await
        }

        fn assert_fresh_recovery_date(response: &Value) {
            let since = response["recovery_since_ms"]
                .as_i64()
                .expect("a changed recovery key has a display date");
            let now = response["now_ms"]
                .as_i64()
                .expect("the Node reports its current time");
            assert!(since > PREVIOUS_RECOVERY_SINCE_MS);
            assert!(since.abs_diff(now) <= RECOVERY_SKEW_MS);
        }

        // Keep request arguments and identity material out of diagnostics. Peer labels and
        // committed authority are enough to locate an admission/dispatch/delivery stall.
        struct IdentityPeer {
            label: &'static str,
            device_id: String,
            target_id: String,
            step: u32,
            node: Arc<Runtime>,
            client: FrameClient,
        }
        impl IdentityPeer {
            fn authority(&self) -> String {
                use crate::runtime::ClientAuthorityState;
                let (generation, state) = self.node.client_membership();
                let principal = match state {
                    ClientAuthorityState::Initializing => "initializing".to_owned(),
                    ClientAuthorityState::Updating => "updating".to_owned(),
                    ClientAuthorityState::Unavailable => "unavailable".to_owned(),
                    ClientAuthorityState::Ready(None) => "uninitialized".to_owned(),
                    ClientAuthorityState::Ready(Some(state)) => {
                        match state.project().and_then(|view| {
                            member_principal(
                                &view,
                                &self.target_id,
                                &test_session(self.device_id.clone()),
                            )
                        }) {
                            Ok(Some(principal)) => format!(
                                "ready:{}:epoch={}:manage={}",
                                principal.source, principal.epoch, principal.can_manage
                            ),
                            Ok(None) => "ready:guest".to_owned(),
                            Err(_) => "ready:principal-refused".to_owned(),
                        }
                    }
                };
                format!("generation={generation},{principal}")
            }
            async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
                self.step += 1;
                let step = self.step;
                let before = self.authority();
                let started = Instant::now();
                eprintln!(
                    "identity-fixture peer={} step={step} wait=rpc method={method} stage=begin authority={before}",
                    self.label
                );
                let result = self.client.call(method, params).await;
                let after = self.authority();
                let elapsed_ms = started.elapsed().as_millis();
                eprintln!(
                    "identity-fixture peer={} step={step} wait=rpc method={method} stage={} elapsed_ms={elapsed_ms} authority={after}",
                    self.label,
                    if result.is_ok() { "ok" } else { "error" }
                );
                if result
                    .as_ref()
                    .err()
                    .is_some_and(|error| error.is::<tokio::time::error::Elapsed>())
                {
                    let timings = self.node.store.take_timings();
                    for timing in timings.iter().rev().take(12).rev() {
                        eprintln!(
                            "identity-fixture peer={} step={step} store={} admission_ms={} queue_ms={} execute_ms={}",
                            self.label,
                            timing.operation,
                            timing.admission_wait.as_millis(),
                            timing.queue_wait.as_millis(),
                            timing.execute.as_millis()
                        );
                    }
                }
                result.with_context(|| format!("identity gateway peer={} step={step} rpc={method} elapsed_ms={elapsed_ms} authority_before=[{before}] authority_after=[{after}]", self.label))
            }
            async fn push(&mut self) -> Result<Value> {
                self.step += 1;
                let step = self.step;
                let started = Instant::now();
                eprintln!(
                    "identity-fixture peer={} step={step} wait=push stage=begin authority={}",
                    self.label,
                    self.authority()
                );
                let result = next_push(&mut self.client).await;
                eprintln!(
                    "identity-fixture peer={} step={step} wait=push stage={} elapsed_ms={} authority={}",
                    self.label,
                    if result.is_ok() { "ok" } else { "error" },
                    started.elapsed().as_millis(),
                    self.authority()
                );
                result.with_context(|| {
                    format!("identity gateway peer={} step={step} wait=push", self.label)
                })
            }
        }

        let dir = std::env::temp_dir().join(format!("vibeface-identity-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let public = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let local = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut config = crate::config::Config::local(public.local_addr()?, vec![], false);
        config.local_listen = local.local_addr()?;
        config.allowed_origins = vec!["https://app.example".into()];
        drop((public, local));
        initialize_node(&dir, &config, &LocalIdentity::generate())?;
        let capability =
            crate::store::Store::open(dir.join("node.sqlite3"))?.bootstrap_capability()?;
        let opened = Instant::now();
        eprintln!("identity-fixture wait=open-node stage=begin");
        let node = Arc::new(
            Runtime::open(&dir)
                .await
                .context("identity gateway setup: open Node")?,
        );
        eprintln!(
            "identity-fixture wait=open-node stage=ok elapsed_ms={}",
            opened.elapsed().as_millis()
        );
        let origin = node.config.public_url.clone();
        let node_id = node.identity.device_id()?;
        let server = tokio::spawn(crate::api::serve(node.clone(), None));
        let result: Result<()> = async {
            let connect = |label: &'static str, identity: LocalIdentity| {
                let (origin, node_id, node) = (origin.clone(), node_id.clone(), node.clone());
                async move {
                    let started = Instant::now();
                    let device_id = identity.device_id()?;
                    eprintln!("identity-fixture peer={label} wait=connect stage=begin");
                    let open = || async {
                        let (socket, _) = tokio::time::timeout(HANDSHAKE_TIMEOUT,
                            tokio_tungstenite::connect_async(format!("{}/api/client", origin.replace("http://", "ws://"))))
                            .await.context("Gateway connection timed out")??;
                        let mut socket = ClientSocket::Client(Box::new(socket));
                        socket.send(Message::Text(json!({"type":"connect","target":node_id}).to_string().into())).await?;
                        FrameClient::from_socket(socket, &identity, &node_id).await
                    };
                    for attempt in 0..100 {
                        match open().await {
                            Ok(client) => {
                                eprintln!("identity-fixture peer={label} wait=connect stage=ok attempt={} elapsed_ms={}", attempt + 1, started.elapsed().as_millis());
                                return Ok::<_, anyhow::Error>(IdentityPeer { label, device_id, target_id: node_id.clone(), step: 0, node: node.clone(), client });
                            }
                            Err(error) => {
                                eprintln!("identity-fixture peer={label} wait=connect stage=attempt-error attempt={} elapsed_ms={} timed_out={}", attempt + 1, started.elapsed().as_millis(), error.is::<tokio::time::error::Elapsed>());
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                        }
                    }
                    let client = open().await.with_context(|| format!("identity gateway peer={label} wait=connect final_attempt=101"))?;
                    Ok(IdentityPeer { label, device_id, target_id: node_id, step: 0, node, client })
                }
            };
            let (root, admin) = (LocalIdentity::generate(), LocalIdentity::generate());
            let mut manager = connect("admin-manager", admin.clone()).await?;
            let public_info = manager.call("info", json!({})).await?;
            assert_eq!(public_info["initialized"], false);
            assert_eq!(public_info["name"], "Node");
            assert!(public_info["network_id"].is_null());
            assert!(public_info.get("connection_entry").is_none());
            assert!(manager.call("directory", json!({})).await.is_err());
            let genesis = Genesis::create(&root, Member::client(&admin, "admin", true)?, Member::node(&node.identity, "node")?)?;
            let recover = json!({"genesis":genesis,"capability":capability.capability});
            assert!(manager.call("recover", json!({"genesis":genesis,"capability":"00".repeat(32)})).await.is_err());
            let created = manager.call("recover", recover.clone()).await?;
            assert_eq!(created["principal"]["can_manage"], true);
            assert_eq!(manager.call("recover", recover).await?["principal"], created["principal"]);
            let network = genesis.network_id.clone();

            let invite = |secret: [u8; 32]| -> Result<Value> {
                let mut record = InviteRecord {
                    network_id: network.clone(),
                    invite_hash: invite_hash(&secret),
                    issuer: admin.device_id()?,
                    expires_at_ms: crate::clock::now_ms() + 60_000,
                    signature: String::new(),
                };
                record.signature = admin.sign_payload(INVITE_DOMAIN, &record.signing_payload()?)?;
                Ok(json!({"record":record}))
            };
            let join = |device: &LocalIdentity, secret: [u8; 32], nonce: &str| -> Result<Value> {
                Ok(json!({"secret":hex::encode(secret),"public_key":device.device_id()?,"kind":"client","name":"phone","commit":join_commit(&device.device_id()?, nonce)?}))
            };
            let code = |request: &Value, nonce: &str| -> Result<String> {
                Ok(short_code(&network, request["invite_id"].as_str().context("invite_id")?, request["device_id"].as_str().context("device")?,
                    request["admin_id"].as_str().context("admin")?, request["admin_nonce"].as_str().context("admin nonce")?, nonce)?)
            };

            let phone = LocalIdentity::generate();
            let join_id = manager.call("invite", invite([1; 32])?).await?["join_id"].clone();
            let mut joiner = connect("phone-joiner", phone.clone()).await?;
            let guest_auth = joiner.call("authenticate", json!({"network_id":network})).await?;
            assert_eq!(guest_auth["principal"], Value::Null);
            assert!(guest_auth.get("network_id").is_none());
            let public_info = joiner.call("info", json!({})).await?;
            assert_eq!(public_info["name"], "Node");
            assert!(public_info["network_id"].is_null());
            assert!(public_info.get("connection_entry").is_none());
            assert!(joiner.call("directory", json!({})).await.is_err());
            assert!(joiner.call("join", join(&LocalIdentity::generate(), [1; 32], &"aa".repeat(32))?).await.is_err(), "join key must be the channel key");
            let nonce = "11".repeat(32);
            let pending = joiner.call("join", join(&phone, [1; 32], &nonce)?).await?;
            assert_eq!((&pending["join_id"], &pending["status"]), (&join_id, &json!("pending")));
            assert_eq!(joiner.call("join", join(&phone, [1; 32], &nonce)?).await?["join_id"], join_id);
            let admin_nonce = "22".repeat(32);
            manager.call("approve", json!({"join_id":join_id,"admin_nonce":admin_nonce})).await?;
            let seen = joiner.call("join_status", json!({"join_id":join_id})).await?;
            assert_eq!(seen["status"], "confirming");
            let phone_code = code(&seen, &nonce)?;
            joiner.call("join_status", json!({"join_id":join_id,"reveal":nonce})).await?;
            let listed = manager.call("join_status", json!({})).await?;
            let request = &listed["requests"][0];
            assert_eq!(code(request, request["joiner_nonce"].as_str().context("revealed nonce")?)?, phone_code);
            let view = node.membership_state().await.context("identity gateway: read authoritative membership")?.project()?;
            let grant = GovernanceEvent::grant(&admin, &view, Member::client(&phone, "phone", true)?)?;
            assert_eq!(manager.call("approve", json!({"join_id":join_id,"event":grant})).await?["status"], "joined");
            let joined = joiner.call("join_status", json!({"join_id":join_id})).await?;
            assert_eq!(joined["state"]["genesis"]["network_id"], network);
            assert_eq!(joiner.call("authenticate", json!({})).await?["principal"]["can_manage"], true);
            let member_info = joiner.call("info", json!({})).await?;
            assert_eq!(member_info["name"], "node");
            assert_eq!(member_info["network_id"], network);
            assert!(member_info.get("connection_entry").is_some());

            let (liar, nonce) = (LocalIdentity::generate(), "33".repeat(32));
            let liar_id = manager.call("invite", invite([2; 32])?).await?["join_id"].clone();
            let mut liar_client = connect("mismatched-commitment-guest", liar.clone()).await?;
            liar_client.call("join", join(&liar, [2; 32], &nonce)?).await?;
            manager.call("approve", json!({"join_id":liar_id,"admin_nonce":"44".repeat(32)})).await?;
            let voided = liar_client.call("join_status", json!({"join_id":liar_id,"reveal":"55".repeat(32)})).await?;
            assert_eq!((&voided["status"], &voided["reason"]), (&json!("rejected"), &json!("commitment_mismatch")));
            assert!(liar_client.call("join_status", json!({"join_id":liar_id,"reveal":nonce})).await.is_err());
            let refused = LocalIdentity::generate();
            let refused_id = manager.call("invite", invite([3; 32])?).await?["join_id"].clone();
            connect("rejected-guest", refused.clone()).await?.call("join", join(&refused, [3; 32], &nonce)?).await?;
            assert_eq!(manager.call("approve", json!({"join_id":refused_id,"reject":true})).await?["status"], "rejected");
            assert!(manager.call("approve", json!({"join_id":refused_id,"admin_nonce":"66".repeat(32)})).await.is_err());

            let set_manage = |issuer: &LocalIdentity, view: &AuthorizationView, device: &LocalIdentity, name: &str, manage: bool| -> Result<GovernanceEvent> {
                GovernanceEvent::unsigned(view, &issuer.device_id()?, GovernanceAction::Grant { member: Member::client(device, name, manage)? })?.sign(issuer)
            };
            let mut listening = connect("phone-demotion-subscriber", phone.clone()).await?;
            listening.call("subscribe", json!({})).await?;
            let view = node.membership_state().await.context("identity gateway: read authoritative membership")?.project()?;
            let demote = set_manage(&admin, &view, &phone, "phone", false)?;
            assert!(joiner.call("grant", json!({"event":demote})).await.is_err(), "issuer must be the session");
            manager.call("grant", json!({"event":demote})).await?;
            manager.call("grant", json!({"event":demote})).await?;
            assert_eq!(joiner.call("authenticate", json!({})).await?["principal"]["can_manage"], false);
            assert!(listening.call("info", json!({})).await.is_err(), "a subscription reconnects to pick up the new permission");
            let view = node.membership_state().await.context("identity gateway: read authoritative membership")?.project()?;
            let mut own = set_manage(&admin, &view, &phone, "phone", true)?;
            own.issuer = phone.device_id()?;
            assert!(joiner.call("grant", json!({"event":own.sign(&phone)?})).await.is_err(), "a demoted device cannot promote itself");
            let stranger = set_manage(&admin, &view, &LocalIdentity::generate(), "stranger", true)?;
            assert!(manager.call("grant", json!({"event":stranger})).await.is_err(), "new devices join through approve");
            let mut alone = GovernanceEvent::unsigned(&view, &admin.device_id()?, GovernanceAction::Grant { member: Member::client(&phone, "phone", false)? })?;
            alone.action = GovernanceAction::Grant { member: Member::client(&admin, "admin", false)? };
            let error = manager.call("grant", json!({"event":alone.sign(&admin)?})).await.unwrap_err();
            assert!(format!("{error:#}").contains(LAST_MANAGER), "{error:#}");
            manager.call("grant", json!({"event":set_manage(&admin, &view, &phone, "phone", true)?})).await?;
            assert_eq!(joiner.call("authenticate", json!({})).await?["principal"]["can_manage"], true);
            let view = node.membership_state().await.context("identity gateway: read authoritative membership")?.project()?;
            let rename = GovernanceEvent::grant(&admin, &view, Member::node(&node.identity, "工作室 Mac")?)?;
            manager.call("grant", json!({"event":rename})).await?;
            assert_eq!(node.membership_state().await.context("identity gateway: read authoritative membership")?.project()?.node(&node_id)?.name, "工作室 Mac", "a manager renames a computer");
            let view = node.membership_state().await.context("identity gateway: read authoritative membership")?.project()?;
            let as_client = GovernanceEvent::grant(&admin, &view, Member::new(&node_id, IdentityKind::Client, "工作室 Mac", false)?)?;
            assert!(manager.call("grant", json!({"event":as_client})).await.is_err(), "a rename keeps the kind");

            let view = node.membership_state().await.context("identity gateway: read authoritative membership")?.project()?;
            let revoke = GovernanceEvent::revoke(&admin, &view, Revocation::new(&phone.device_id()?, None)?)?;
            assert!(joiner.call("revoke", json!({"event":revoke})).await.is_err(), "issuer must be the session");
            let mut last = GovernanceEvent::unsigned(&view, &admin.device_id()?, GovernanceAction::Revoke(Revocation::new(&phone.device_id()?, None)?))?;
            last.action = GovernanceAction::Revoke(Revocation::new(&admin.device_id()?, None)?);
            manager.call("grant", json!({"event":set_manage(&admin, &view, &phone, "phone", false)?})).await?;
            let error = manager.call("revoke", json!({"event":last.sign(&admin)?})).await.unwrap_err();
            assert!(format!("{error:#}").contains(LAST_MANAGER), "{error:#}");
            let view = node.membership_state().await.context("identity gateway: read authoritative membership")?.project()?;
            let mut forged = GovernanceEvent::unsigned(&view, &admin.device_id()?, GovernanceAction::Revoke(Revocation::new(&node_id, None)?))?;
            forged.issuer = phone.device_id()?;
            let error = joiner.call("revoke", json!({"event":forged.sign(&phone)?})).await.unwrap_err();
            assert!(format!("{error:#}").contains("management permission required"), "{error:#}");
            let mut watching = connect("phone-revocation-subscriber", phone.clone()).await?;
            watching.call("subscribe", json!({})).await?;
            let leave = GovernanceEvent::revoke(&phone, &view, Revocation::new(&phone.device_id()?, None)?)?;
            let mut updates = node.events.subscribe();
            assert_eq!(joiner.call("revoke", json!({"event":leave})).await?["revoked"], true, "an ordinary client leaves on its own");
            assert!(std::iter::from_fn(|| updates.try_recv().ok()).any(|update| crate::runtime::is_reread(&update.payload)),
                "open pages are told to reread the device list once a device leaves");
            assert!(joiner.call("revoke", json!({"event":leave})).await.is_err(), "a left device cannot sign again");
            assert!(joiner.call("directory", json!({})).await.is_err());
            assert_eq!(joiner.call("authenticate", json!({})).await?["revoked"], true);
            assert!(joiner.call("join_status", json!({"join_id":join_id})).await.is_err());
            let revoked_info = joiner.call("info", json!({})).await?;
            assert_eq!(revoked_info["name"], "Node");
            assert!(revoked_info["network_id"].is_null());
            assert!(revoked_info.get("connection_entry").is_none());
            assert!(watching.call("info", json!({})).await.is_err(), "the revoked device's subscription is closed");
            let rejoin = manager.call("invite", invite([4; 32])?).await?["join_id"].clone();
            let error = connect("revoked-phone-rejoin", phone.clone()).await?.call("join", join(&phone, [4; 32], &nonce)?).await.unwrap_err();
            assert!(format!("{error:#}").contains("already a member or was revoked"), "{error:#}");
            let fresh = LocalIdentity::generate();
            let mut rejoining = connect("fresh-key-rejoiner", fresh.clone()).await?;
            assert_eq!(rejoining.call("join", join(&fresh, [4; 32], &nonce)?).await?["status"], "pending", "a new key joins with a new link");
            manager.call("approve", json!({"join_id":rejoin,"admin_nonce":admin_nonce})).await?;
            rejoining.call("join_status", json!({"join_id":rejoin,"reveal":nonce})).await?;
            let grant = GovernanceEvent::grant(&admin, &node.membership_state().await.context("identity gateway: read authoritative membership")?.project()?, Member::client(&fresh, "phone", false)?)?;
            assert_eq!(manager.call("approve", json!({"join_id":rejoin,"event":grant})).await?["status"], "joined");
            assert_eq!(rejoining.call("authenticate", json!({})).await?["principal"]["can_manage"], false);
            rejoining.call("subscribe", json!({})).await?;
            manager.call("subscribe", json!({})).await?;
            let later = LocalIdentity::generate();
            manager.call("invite", invite([5; 32])?).await?;
            connect("later-guest", later.clone()).await?.call("join", join(&later, [5; 32], &nonce)?).await?;
            for client in [&mut manager, &mut rejoining] {
                assert!(crate::runtime::is_reread(&client.push().await?),
                    "a new join tells every open page to reread, and tells nothing about the request");
            }

            let replacement = LocalIdentity::generate();
            let before = node.membership_state().await.context("identity gateway: read authoritative membership")?;
            let next = LocalIdentity::generate();
            let members = vec![
                Member::client(&admin, "admin", true)?,
                Member::client(&replacement, "new laptop", true)?,
                Member::node(&node.identity, "node")?,
            ];
            let now = crate::clock::now_ms_u64();
            let checkpoint = RootCheckpoint::recovery(&before, &root, &next.device_id()?, members.clone(), vec![], now)?;
            let backdated = RootCheckpoint::recovery(&before, &root, &next.device_id()?, members.clone(), vec![], 0)?;
            let dropped = RootCheckpoint::recovery(&before, &root, &next.device_id()?, vec![Member::client(&replacement, "new laptop", true)?], vec![], now)?;
            let mut recovering = connect("replacement-root-recovery", replacement.clone()).await?;
            let read_with = |signer: &LocalIdentity, checkpoints: &[&RootCheckpoint]| -> Result<Value> {
                let expires = crate::clock::now_ms() + 60_000;
                let payload = format!(r#"{{"device_id":"{}","expires_at_ms":{expires},"network_id":"{network}"}}"#, replacement.device_id()?);
                Ok(json!({"expires_at_ms":expires,"signature":signer.sign_payload(RECOVERY_READ_DOMAIN, payload.as_bytes())?,"checkpoints":checkpoints}))
            };
            let read = |signer: &LocalIdentity| read_with(signer, &[]);
            assert!(recovering.call("recovery_state", read(&admin)?).await.is_err(), "only the root may read");
            assert_eq!(recovering.call("recovery_state", read(&root)?).await?["state"]["genesis"]["network_id"], network);
            let submit = |checkpoints: Vec<&RootCheckpoint>| json!({"genesis":genesis,"checkpoints":checkpoints});
            let refused = |error: anyhow::Error, reason: &str| assert!(format!("{error:#}").contains(reason), "{error:#}");
            assert!(recovering.call("recover", submit(vec![&dropped])).await.is_err());
            refused(recovering.call("recover", submit(vec![&backdated])).await.unwrap_err(), RECOVERY_TOO_OLD);
            set_old_recovery_date(&node).await?;
            let first_since = manager.call("authenticate", json!({})).await?["recovery_since_ms"].clone();
            assert_eq!(first_since, PREVIOUS_RECOVERY_SINCE_MS);
            let waiting = recovering.call("recover", submit(vec![&checkpoint])).await?;
            assert!(crate::runtime::is_reread(&manager.push().await?), "a waiting recovery reaches open manager pages at once");
            assert_eq!((&waiting["principal"], &waiting["recovery"]["status"]), (&Value::Null, &json!("waiting")));
            assert_eq!(waiting["network_id"], network);
            assert_eq!(waiting["recovery"]["checkpoint_hash"], checkpoint.hash()?);
            assert_eq!(waiting["recovery"]["effective_at_ms"], checkpoint.effective_at_ms());
            assert_eq!(recovering.call("recover", submit(vec![&checkpoint])).await?["recovery"], waiting["recovery"], "a retry changes nothing");
            assert_eq!(recovering.call("authenticate", json!({})).await?["recovery"], waiting["recovery"], "readback preserves the exact recovery checkpoint");
            let mut unrelated = connect("unrelated-guest", LocalIdentity::generate()).await?;
            let unrelated_auth = unrelated.call("authenticate", json!({})).await?;
            assert!(unrelated_auth["recovery"].is_null(), "another device cannot read the waiting recovery summary");
            assert!(unrelated_auth.get("network_id").is_none());
            assert!(recovering.call("directory", json!({})).await.is_err(), "a waiting device reads nothing");
            let seen = manager.call("authenticate", json!({})).await?;
            assert_eq!((&seen["view"]["pending"]["checkpoint"], &seen["recovery_since_ms"]), (&json!(checkpoint.hash()?), &first_since));
            refused(recovering.call("recovery_state", read(&root)?).await.unwrap_err(), vibeface_secure::membership::RECOVERY_WAITING);
            let veto = GovernanceEvent::unsigned(&node.membership_state().await.context("identity gateway: read authoritative membership")?.project()?, &admin.device_id()?, GovernanceAction::Veto { checkpoint: checkpoint.hash()?, at_ms: now })?.sign(&admin)?;
            assert!(recovering.call("veto", json!({"event":veto})).await.is_err(), "only a manager in effect stops it");
            let stopped = manager.call("veto", json!({"event":veto})).await?;
            assert_eq!(stopped["view"]["stopped"], json!([checkpoint.hash()?]));
            assert_eq!(manager.call("veto", json!({"event":veto})).await?["view"], stopped["view"], "a retry changes nothing");
            let stopped_summary = recovering.call("authenticate", json!({})).await?;
            assert_eq!(stopped_summary["recovery"], json!({"status":"stopped","checkpoint_hash":checkpoint.hash()?}));
            assert_eq!(stopped_summary["network_id"], network);
            assert_eq!(recovering.call("authenticate", json!({})).await?["recovery"], stopped_summary["recovery"]);
            let unrelated_auth = unrelated.call("authenticate", json!({})).await?;
            assert!(unrelated_auth["recovery"].is_null(), "another device cannot read the stopped recovery summary");
            assert!(unrelated_auth.get("network_id").is_none());
            refused(recovering.call("recovery_state", read_with(&next, &[&checkpoint])?).await.unwrap_err(), vibeface_secure::membership::RECOVERY_STOPPED);
            recovering.call("recovery_state", read(&root)?).await?;
            // A guest sends events only to carry its file's vetoes; anything else is dropped.
            let before = node.membership_state().await.context("identity gateway: read authoritative membership")?;
            let stray = GovernanceEvent::grant(&admin, &before.project()?, Member::client(&LocalIdentity::generate(), "stray", true)?)?;
            recovering.call("recover", json!({"genesis":genesis,"checkpoints":[&checkpoint],"events":[stray]})).await?;
            assert_eq!(node.membership_state().await.context("identity gateway: read authoritative membership")?, before, "a retry with other events changes nothing");

            let (next, stopped) = (LocalIdentity::generate(), node.membership_state().await.context("identity gateway: read authoritative membership")?);
            let effective = RootCheckpoint::recovery(&stopped, &root, &next.device_id()?, members, vec![], 0)?;
            let mut state = stopped.clone();
            state.recover(effective.clone())?;
            node.install_membership(state).await.context("identity gateway: install fixture effective recovery")?;
            let recovered = recovering.call("authenticate", json!({})).await?;
            assert_eq!((&recovered["principal"]["can_manage"], &recovered["principal"]["epoch"]), (&json!(true), &json!(3)));
            assert_fresh_recovery_date(&recovered);
            let chain = [&checkpoint, &effective];
            refused(recovering.call("recovery_state", read_with(&root, &chain)?).await.unwrap_err(), vibeface_secure::membership::SUPERSEDED);
            let after = node.membership_state().await.context("identity gateway: read authoritative membership")?;
            // The new file carries the veto, without which the root could not have signed again.
            let carrying = |checkpoints: Vec<&RootCheckpoint>| json!({"genesis":genesis,"checkpoints":checkpoints,"events":after.events});
            let stale = RootCheckpoint::rotation(&after, &root, &LocalIdentity::generate().device_id()?, now)?;
            refused(recovering.call("recover", carrying(vec![&checkpoint, &effective, &stale])).await.unwrap_err(), vibeface_secure::membership::SUPERSEDED);
            assert!(recovering.call("recover", submit(vec![&dropped])).await.is_err(), "a rival of the installed recovery conflicts");
            let read_next = recovering.call("recovery_state", read_with(&next, &chain)?).await?;
            assert_eq!(read_next["state"]["checkpoints"][1], serde_json::to_value(&effective)?);
            let rotated = RootCheckpoint::rotation(&after, &next, &LocalIdentity::generate().device_id()?, now)?;
            set_old_recovery_date(&node).await?;
            assert_eq!(recovering.call("directory", json!({})).await?["recovery_since_ms"], PREVIOUS_RECOVERY_SINCE_MS);
            // The veto that let the root sign again is this Node's own history; the file need not carry it here.
            let first_rotation = recovering.call("recover", submit(vec![&checkpoint, &effective, &rotated])).await?;
            assert_fresh_recovery_date(&first_rotation);
            let second_rotation = recovering.call("recover", carrying(vec![&checkpoint, &effective, &rotated])).await?;
            assert_eq!(second_rotation["recovery_since_ms"], first_rotation["recovery_since_ms"]);
            let directory = recovering.call("directory", json!({})).await?;
            assert_fresh_recovery_date(&directory);
            assert_eq!(directory["recovery_since_ms"], first_rotation["recovery_since_ms"]);
            assert_eq!(node.membership_state().await.context("identity gateway: read authoritative membership")?.project()?.recovery_key, rotated.recovery_key);
            assert!(recovering.call("recovery_state", read(&next)?).await.is_err(), "a rotation supersedes the file too");

            assert!(vibeface_client::Connection::open(&origin, &vibeface_secure::Identity::from_secret_hex(&admin.secret_key_hex)?, &LocalIdentity::generate().device_id()?).await.is_err());

            let ws = |page: &str| -> Result<_> {
                let mut request = format!("{}/api/client", origin.replace("http://", "ws://")).into_client_request()?;
                request.headers_mut().insert("origin", page.parse()?);
                Ok(request)
            };
            let (socket, _) = tokio_tungstenite::connect_async(ws("https://app.example")?).await?;
            let mut socket = ClientSocket::Client(Box::new(socket));
            socket.send(Message::Text(json!({"type":"connect","target":node_id}).to_string().into())).await?;
            let client = FrameClient::from_socket(socket, &admin, &node_id).await.context("identity gateway allowed-origin admin handshake")?;
            let mut cross = IdentityPeer { label: "allowed-origin-admin", device_id: admin.device_id()?, target_id: node_id.clone(), step: 0, node: node.clone(), client };
            assert_eq!(cross.call("authenticate", json!({})).await?["principal"]["can_manage"], true);
            assert!(tokio_tungstenite::connect_async(ws("https://evil.example")?).await.is_err());
            // A target outside the network is refused before it would wait for a slot.
            let full = node.forwards.slots.clone().try_acquire_many_owned(u32::try_from(node.config.forwarding.sessions)?)?;
            let (socket, _) = tokio_tungstenite::connect_async(ws("https://app.example")?).await?;
            let mut socket = ClientSocket::Client(Box::new(socket));
            socket.send(Message::Text(json!({"type":"connect","target":LocalIdentity::generate().device_id()?}).to_string().into())).await?;
            let Some(Ok(Message::Text(refusal))) = socket.next().await else { bail!("the Gateway closed without a refusal") };
            assert_eq!(serde_json::from_str::<Value>(&refusal)?["code"], "target_not_member");
            drop(full);
            let http = reqwest::Client::builder().no_proxy().build()?;
            let other = http.post(format!("{origin}/api/local/setup")).header("origin", "https://app.example").json(&json!({})).send().await?;
            assert_eq!(other.status(), 403);
            // A page of an allowed origin served elsewhere reads which device answers here; any other page cannot.
            let info = http.get(format!("{origin}/api/info")).header("origin", "https://app.example").send().await?;
            assert_eq!(info.headers().get("access-control-allow-origin").map(|v| v.as_bytes()), Some(&b"https://app.example"[..]));
            assert_eq!(info.json::<Value>().await?["device_id"], node_id);
            assert_eq!(http.get(format!("{origin}/api/info")).header("origin", "https://evil.example").send().await?.status(), 403);
            let own = http.get(format!("{origin}/api/info")).send().await?;
            assert!(own.status().is_success() && own.headers().get("access-control-allow-origin").is_none());
            Ok(())
        }
        .await;
        let server_finished = server.is_finished();
        let cleanup_started = Instant::now();
        eprintln!(
            "identity-fixture wait=cleanup stage=begin scenario_ok={} gateway_finished={server_finished}",
            result.is_ok()
        );
        server.abort();
        let _ = server.await;
        node.shutdown().await;
        eprintln!(
            "identity-fixture wait=cleanup stage=ok elapsed_ms={}",
            cleanup_started.elapsed().as_millis()
        );
        drop(node);
        std::fs::remove_dir_all(&dir)?;
        result.with_context(|| format!("identity gateway scenario failed; gateway_finished_before_cleanup={server_finished}"))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn node_list_reports_the_authenticated_sessions_inbound_path() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vibeface-route-{}", uuid::Uuid::new_v4()));
        let gateway_id = LocalIdentity::generate();
        let target_id = LocalIdentity::generate();
        let gateway_device = gateway_id.device_id()?;
        let target_device = target_id.device_id()?;
        let membership = gateway_id
            .sign_network_fixture(1, vec![gateway_device.clone(), target_device.clone()])?;
        let admin = gateway_id.fixture_admin();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let local = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut config = crate::config::Config::local(listener.local_addr()?, vec![], false);
        config.local_listen = local.local_addr()?;
        config.network.bind = Some("127.0.0.1:0".parse()?);
        config.providers.codex_app_server.socket = Some(dir.join("unavailable.sock"));
        let open_node = |name: &str, identity: &LocalIdentity| {
            let data_dir = dir.join(name);
            initialize_node(&data_dir, &config, identity)?;
            Ok::<_, anyhow::Error>(data_dir)
        };
        let gateway = Arc::new(Runtime::open(&open_node("gateway", &gateway_id)?).await?);
        let target = Arc::new(Runtime::open(&open_node("target", &target_id)?).await?);
        drop((listener, local));
        let server = tokio::spawn(crate::api::serve(gateway.clone(), None));
        let result: Result<()> = async {
            for node in [&gateway, &target] {
                node.install_membership(membership.clone()).await?;
                node.start().await?;
            }
            gateway.net()?.learn(&target.net()?.addr()).await;
            target.net()?.learn(&gateway.net()?.addr()).await;
            let url = config.public_url.replace("http://", "ws://") + "/api/client";
            let open = |device: String, identity: LocalIdentity| {
                let url = url.clone();
                async move {
                    let (socket, _) = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
                        loop {
                            match tokio_tungstenite::connect_async(&url).await {
                                Err(tokio_tungstenite::tungstenite::Error::Io(error))
                                    if error.kind() == std::io::ErrorKind::ConnectionRefused =>
                                {
                                    tokio::time::sleep(Duration::from_millis(20)).await;
                                }
                                result => return result,
                            }
                        }
                    })
                    .await??;
                    let mut socket = ClientSocket::Client(Box::new(socket));
                    socket
                        .send(Message::Text(
                            json!({"type":"connect","target":device}).to_string().into(),
                        ))
                        .await?;
                    FrameClient::from_socket(socket, &identity, &device).await
                }
            };

            let read = json!({"method":"nodes"});
            let mut direct = open(gateway_device.clone(), admin.clone()).await?;
            let via_websocket = direct.call("rpc", read.clone()).await?;
            assert_eq!(via_websocket["session_path"]["kind"], "websocket");
            assert!(via_websocket["session_path"]["checked_at_ms"].is_i64());

            let mut forwarded = open(target_device.clone(), admin).await?;
            let via_gateway = forwarded.call("rpc", read.clone()).await?;
            let observed = &via_gateway["session_path"];
            assert_eq!(observed["kind"], "quic");
            assert_eq!(observed["upstream_device_id"], gateway_device);
            assert_eq!(observed["return_path"], json!({"kind":"direct"}));
            assert!(observed["checked_at_ms"].is_i64());

            let mut guest = open(target_device, LocalIdentity::generate()).await?;
            assert!(guest.call("rpc", read).await.is_err());
            Ok(())
        }
        .await;
        server.abort();
        let _ = server.await;
        target.shutdown().await;
        gateway.shutdown().await;
        drop((target, gateway));
        std::fs::remove_dir_all(dir)?;
        result
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_busy_gateway_queues_browsers_in_order_and_refuses_past_its_queue() -> Result<()> {
        async fn text(socket: &mut ClientSocket) -> Result<Value> {
            match tokio::time::timeout(Duration::from_secs(5), socket.next()).await? {
                Some(Ok(Message::Text(text))) => Ok(serde_json::from_str(&text)?),
                other => bail!("expected a text frame, got {other:?}"),
            }
        }

        let dir = std::env::temp_dir().join(format!("vibeface-queue-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let public = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let local = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut config = crate::config::Config::local(public.local_addr()?, vec![], false);
        config.local_listen = local.local_addr()?;
        config.forwarding.sessions = 1;
        config.forwarding.queue = 1;
        config.forwarding.any = true;
        config.forwarding.per_ip = std::num::NonZeroUsize::new(1);
        config.forwarding.trusted_proxies = vec!["127.0.0.1".parse()?];
        drop((public, local));
        initialize_node(&dir, &config, &LocalIdentity::generate())?;
        let node = Arc::new(Runtime::open(&dir).await?);
        let origin = node.config.public_url.clone();
        let server = tokio::spawn(crate::api::serve(node.clone(), None));
        let result: Result<()> = async {
            use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};
            let origin = &origin;
            // The trusted proxy on loopback names each browser's address.
            let request = |address: &'static str| -> Result<_> {
                let mut request = format!("{}/api/client", origin.replace("http://", "ws://"))
                    .into_client_request()?;
                request.headers_mut().insert("x-real-ip", address.parse()?);
                Ok(request)
            };
            let open = |address: &'static str| async move {
                for _ in 0..100 {
                    if let Ok((socket, _)) =
                        tokio_tungstenite::connect_async(request(address)?).await
                    {
                        let mut socket = ClientSocket::Client(Box::new(socket));
                        let target = LocalIdentity::generate().device_id()?;
                        let connect = json!({"type":"connect","target":target});
                        socket
                            .send(Message::Text(connect.to_string().into()))
                            .await?;
                        return Ok(socket);
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                bail!("the Gateway did not open")
            };
            let held = node.forwards.slots.clone().try_acquire_owned()?;
            let mut first = open("203.0.113.1").await?;
            assert_eq!(
                text(&mut first).await?,
                json!({"type":"queued","position":1})
            );
            // Refused before the upgrade, whatever its target, so it takes no shared socket.
            match tokio_tungstenite::connect_async(request("203.0.113.1")?).await {
                Err(tungstenite::Error::Http(response)) => assert_eq!(response.status(), 429),
                other => bail!("an address holds one connection: {:?}", other.map(|_| ())),
            }
            let mut second = open("203.0.113.2").await?;
            assert_eq!(
                text(&mut second).await?["code"],
                "gateway_busy",
                "the queue holds one"
            );
            drop(held);
            let mut turn = text(&mut first).await?;
            while turn == json!({"type":"queued","position":1}) {
                turn = text(&mut first).await?;
            }
            assert_eq!(turn, json!({"type":"queued","position":0}));
            assert_eq!(
                text(&mut first).await?["code"],
                "target_unreachable",
                "the waiting session went on to its target"
            );
            assert!(
                node.forwards
                    .waiting
                    .lock()
                    .expect("forwarding queue")
                    .is_empty()
            );
            drop(first);
            open("203.0.113.1")
                .await
                .context("the ended connection kept its address's share")?;
            Ok(())
        }
        .await;
        server.abort();
        let _ = server.await;
        node.shutdown().await;
        drop(node);
        std::fs::remove_dir_all(&dir)?;
        result
    }

    #[test]
    fn a_paced_session_moves_its_rate_after_a_one_second_burst() {
        let start = Instant::now();
        let mut pace = Pace::new(NonZeroU32::new(1000).unwrap(), start);
        assert_eq!(pace.delay(1000, start), Duration::ZERO);
        assert_eq!(pace.delay(500, start), Duration::from_millis(500));
        assert_eq!(
            pace.delay(0, start + Duration::from_millis(500)),
            Duration::ZERO,
            "waiting pays the debt"
        );
        assert_eq!(
            pace.delay(2000, start + Duration::from_secs(10)),
            Duration::from_secs(1),
            "idle time saves at most a second's worth"
        );
    }

    #[test]
    fn rpc_client_identity_is_bound_to_the_noise_principal() {
        use crate::command::{business_fixture, business_params};
        let mut input = business_fixture(json!({"method":"notifications"}));
        bind_client_identity(&mut input, "actual-client").unwrap();
        assert_eq!(
            business_params(&input).value(),
            &json!({"client_id":"actual-client"})
        );
        for method in ["register_push", "unregister_push"] {
            let mut input = business_fixture(json!({"method":method}));
            bind_client_identity(&mut input, "actual-client").unwrap();
            assert_eq!(
                business_params(&input).value()["client_id"],
                "actual-client"
            );
            assert!(
                bind_client_identity(
                    &mut business_fixture(json!({"method":method,"client_id":"other"})),
                    "actual-client",
                )
                .is_err()
            );
        }
        let original = json!({"method":"message","attestation":{"device_id":"actual-client"},"request":{"client_id":"business-data"}});
        let mut receipt =
            business_fixture(json!({"method":"input_receipt","original_input":original}));
        bind_client_identity(&mut receipt, "actual-client").unwrap();
        assert_eq!(
            business_params(&receipt).value(),
            &json!({"original_input":original,"client_id":"actual-client"})
        );
        for (value, error) in [
            (
                json!({"method":"input_receipt","original_input":{"attestation":{"device_id":"other"}},"attestation":{"device_id":"other"},"client_id":"other"}),
                "the original input is signed by another device",
            ),
            (
                json!({"attestation":{"device_id":"other"}}),
                "the write is signed by another device",
            ),
            (
                json!({"method":"unknown","client_id":"other"}),
                "client_id differs from authenticated client",
            ),
            (
                json!({"method":"ack","client_id":null}),
                "client_id differs from authenticated client",
            ),
        ] {
            assert_eq!(
                bind_client_identity(&mut business_fixture(value), "actual-client")
                    .unwrap_err()
                    .to_string(),
                error
            );
        }
        let mut unknown = business_fixture(
            json!({"method":"operate","request":{"action":{"response":{"client_id":"business-data"}}}}),
        );
        bind_client_identity(&mut unknown, "actual-client").unwrap();
        assert_eq!(
            business_params(&unknown).value(),
            &json!({"request":{"action":{"response":{"client_id":"business-data"}}}})
        );
    }

    #[test]
    fn an_undecodable_request_is_answered_without_closing_the_channel() {
        let error = anyhow::anyhow!("invalid client request");
        // `JSON.stringify` writes a lone surrogate as an escape serde_json refuses.
        let log = br#"{"id":"r1","method":"log","params":{"records":[{"message":"\ud83d"}]}}"#;
        assert!(serde_json::from_slice::<WireRequest>(log).is_err());
        let answer = undecodable_request(log, &error).expect("answered");
        assert_eq!(
            (answer.id.as_str(), answer.code),
            ("r1", Some(crate::logging::Refused::REJECTED))
        );
        let other = br#"{"id":"r2","method":"info","params":{"x":"\udc00"}}"#;
        assert_eq!(
            undecodable_request(other, &error).unwrap().code,
            Some("invalid_request")
        );
        let invalid = br#"{"id":"r3","method":"info","params":1}"#;
        assert_eq!(
            undecodable_request(invalid, &error).unwrap().code,
            Some("invalid_request")
        );
        assert!(undecodable_request(br#"{"id":"","method":"info"}"#, &error).is_none());
        assert!(undecodable_request(b"not json", &error).is_none());
    }

    #[test]
    fn encrypted_and_join_boundaries_keep_distinct_envelope_rules() {
        for wire in [
            json!({"id":"valid","method":"info","params":null}),
            json!({"id":"valid","method":"info","params":[]}),
            json!({"id":"valid","method":"info","params":1}),
            json!({"id":"valid","method":"info"}),
            json!({"id":"valid","method":1,"params":{}}),
            json!({"id":"valid","method":"info","params":{},"extra":true}),
            json!({"id":"valid","method":"","params":{}}),
            json!({"id":"valid","method":"x".repeat(65),"params":{}}),
        ] {
            let decoded = serde_json::from_value::<WireRequest>(wire)
                .map_err(anyhow::Error::from)
                .and_then(WireRequest::decode);
            assert!(decoded.is_err());
        }
        let known = serde_json::from_value::<WireRequest>(
            json!({"id":"valid","method":"info","params":{}}),
        )
        .unwrap()
        .decode()
        .unwrap();
        assert!(matches!(known.input, Ok(ClientCommand::Info(_))));
        let unknown =
            serde_json::from_value::<WireRequest>(json!({"id":"valid","method":" ","params":{}}))
                .unwrap()
                .decode()
                .unwrap();
        assert!(matches!(
            unknown.input,
            Err(command::CommandRejection::OuterName)
        ));
        for wire in [
            json!({"method":"info","params":{}}),
            json!({"method":"join_status","params":null}),
        ] {
            assert_eq!(
                decode_join_request(wire).unwrap_err().to_string(),
                "a join connection only joins"
            );
        }
        for method in ["join_check", "join", "join_status", "join_withdraw"] {
            assert!(decode_join_request(json!({"method":method,"params":{},"extra":true})).is_ok());
        }
    }

    #[test]
    fn channel_requests_require_bounded_ids_and_object_params() {
        let mut request = WireRequest {
            id: "valid:request-._1".into(),
            method: "info".into(),
            params: json!({}),
        };
        assert!(validate_request(&request).is_ok());
        request.id = "a".repeat(128);
        assert!(validate_request(&request).is_ok());
        request.params = json!("untyped payload");
        assert!(validate_request(&request).is_err());
        request.params = json!({});
        for id in ["", "\n", "bad/id", "bad id", "é", &"a".repeat(129)] {
            request.id = id.into();
            assert_eq!(
                validate_request(&request).unwrap_err().to_string(),
                "invalid request ID"
            );
        }
    }
}
