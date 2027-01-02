//! Stateless outbound WebSocket gateway attach for NAT-proof discovery and forwarding.
//!
//! Personal Nodes dial out over TLS WebSocket to `GET /api/gateway/attach` on the official
//! public node (or any self-hosted Node with `forwarding.any = true`). The gateway keeps only an
//! in-memory connection table and writes zero user state to disk.
//!
//! Multiplexed binary frames share one WebSocket per attached Node:
//! `[kind: u8][stream_id: u32 BE][payload...]`.
//! Gateway-initiated streams use odd IDs (`1, 3, 5, ...`); Node-initiated streams use even IDs
//! (`2, 4, 6, ...`).

use crate::{
    api::mcp::{MCP_FORWARD_MAX_FRAME, MCP_FORWARD_RPC_TIMEOUT},
    clock::now_ms,
    net::{self, Unanswered},
    runtime::Runtime,
};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use axum::extract::ws::{Message as AxumMessage, WebSocket};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::{SinkExt as _, StreamExt as _};
use rand::{RngCore as _, rngs::OsRng};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{
        Arc, Mutex, RwLock, Weak,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio_tungstenite::tungstenite::{Message as TungMessage, protocol::WebSocketConfig};
use vibeface_protocol::client_frame::{FrameKind, HEADER_BYTES, decode_header, encode_header};
use vibeface_secure::{Channel, Handshake};

mod join;
pub(crate) use join::JoinAttach;

const ATTACH_DOMAIN: &[u8] = b"vibeface:gateway-attach:v1";
const PEER_NOISE_PROLOGUE_PREFIX: &[u8] = b"vibeface:gateway-peer:v1:";

pub const MAX_ATTACHED_NODES: usize = 4096;
pub const MAX_ATTACH_PER_IP: usize = 64;
pub const MAX_STREAMS_PER_NODE: usize = 64;
pub const MAX_GATEWAY_STREAMS: usize = 2048;
pub const MAX_INBOUND_PEER_STREAMS_PER_SOURCE: usize = 16;
pub const MAX_DISCOVER_IDS: usize = 64;
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024 + 4096;
const MAX_HANDSHAKE_BYTES: usize = 16 * 1024;
const STREAM_QUEUE_DEPTH: usize = 64;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const INBOUND_PEER_TIMEOUT: Duration = Duration::from_secs(30);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(25);
const IDLE_TIMEOUT: Duration = Duration::from_secs(75);
const WS_SEND_TIMEOUT: Duration = Duration::from_secs(30);
const DISCOVER_INTERVAL: Duration = Duration::from_secs(60);
const RECONNECT_MIN: Duration = Duration::from_millis(500);
const RECONNECT_MAX: Duration = Duration::from_secs(8);
const DISCOVER_MIN_GAP: Duration = Duration::from_secs(2);
const CLOCK_SKEW_MS: u64 = 300_000;
const HEADER_LEN: usize = 5;

const KIND_OPEN_MCP: u8 = 1;
const KIND_MCP_RESP: u8 = 2;
const KIND_OPEN_CLIENT: u8 = 3;
const KIND_DATA: u8 = 4;
const KIND_CLOSE: u8 = 5;
const KIND_OPEN_PEER: u8 = 6;
const KIND_DISCOVER_REQ: u8 = 7;
const KIND_DISCOVER_RESP: u8 = 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ChallengeMsg {
    #[serde(rename = "type")]
    kind: String,
    gateway_id: String,
    nonce: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RegisterMsg {
    #[serde(rename = "type")]
    kind: String,
    device_id: String,
    ts_ms: i64,
    sig: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RegisteredMsg {
    #[serde(rename = "type")]
    kind: String,
    device_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DiscoverReq {
    device_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverReply {
    pub online: Vec<String>,
}

fn attach_signing_bytes(gateway_id: &str, nonce: &str, ts_ms: i64) -> Vec<u8> {
    let mut out =
        Vec::with_capacity(ATTACH_DOMAIN.len() + 1 + gateway_id.len() + 1 + nonce.len() + 1 + 8);
    out.extend_from_slice(ATTACH_DOMAIN);
    out.push(0);
    out.extend_from_slice(gateway_id.as_bytes());
    out.push(0);
    out.extend_from_slice(nonce.as_bytes());
    out.push(0);
    out.extend_from_slice(&ts_ms.to_le_bytes());
    out
}

fn encode_frame(kind: u8, stream_id: u32, payload: &[u8]) -> Result<Vec<u8>> {
    ensure!(payload.len() <= MAX_FRAME_BYTES, "gateway frame too large");
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.push(kind);
    out.extend_from_slice(&stream_id.to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

fn decode_frame(bytes: &[u8]) -> Result<(u8, u32, &[u8])> {
    ensure!(bytes.len() >= HEADER_LEN, "gateway frame too short");
    ensure!(
        bytes.len() - HEADER_LEN <= MAX_FRAME_BYTES,
        "gateway frame too large"
    );
    let kind = bytes[0];
    let stream_id = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    Ok((kind, stream_id, &bytes[HEADER_LEN..]))
}

fn encode_open_peer(device_id: &str, alpn: &[u8]) -> Result<Vec<u8>> {
    let mut raw = [0u8; 32];
    hex::decode_to_slice(device_id, &mut raw).context("invalid device ID for peer open")?;
    ensure!(
        !alpn.is_empty() && alpn.len() <= u8::MAX as usize,
        "invalid ALPN length"
    );
    let mut out = Vec::with_capacity(33 + alpn.len());
    out.extend_from_slice(&raw);
    out.push(alpn.len() as u8);
    out.extend_from_slice(alpn);
    Ok(out)
}

fn decode_open_peer(payload: &[u8]) -> Result<(String, &'static [u8])> {
    ensure!(payload.len() >= 34, "open_peer payload too short");
    let device_id = hex::encode(&payload[..32]);
    vibeface_secure::validate_device_id(&device_id).map_err(|e| anyhow!("{e}"))?;
    let alpn_len = payload[32] as usize;
    ensure!(
        payload.len() == 33 + alpn_len,
        "open_peer ALPN length mismatch"
    );
    let raw_alpn = &payload[33..];
    let alpn: &'static [u8] = if raw_alpn == net::SYNC {
        net::SYNC
    } else if raw_alpn == net::RPC {
        net::RPC
    } else if raw_alpn == net::JOIN {
        net::JOIN
    } else {
        bail!("unsupported gateway peer ALPN");
    };
    Ok((device_id, alpn))
}

fn peer_noise_prologue(alpn: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(PEER_NOISE_PROLOGUE_PREFIX.len() + alpn.len());
    out.extend_from_slice(PEER_NOISE_PROLOGUE_PREFIX);
    out.extend_from_slice(alpn);
    out
}

fn build_ws_url(gateway_origin: &str) -> Result<String> {
    let parsed = net::http_origin(gateway_origin)?;
    let ws_scheme = match parsed.scheme() {
        "https" => "wss",
        "http" => "ws",
        other => bail!("unsupported gateway scheme: {other}"),
    };
    let host = parsed.host_str().context("gateway URL has no host")?;
    let authority = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    Ok(format!("{ws_scheme}://{authority}/api/gateway/attach"))
}

pub(crate) fn encode_client_ws_message(msg: &AxumMessage) -> Result<Option<Vec<u8>>> {
    let (kind, bytes): (_, &[u8]) = match msg {
        AxumMessage::Binary(bytes) => (FrameKind::Binary, bytes),
        AxumMessage::Text(text) => (FrameKind::Text, text.as_str().as_bytes()),
        AxumMessage::Ping(bytes) => (FrameKind::Ping, bytes),
        AxumMessage::Pong(bytes) => (FrameKind::Pong, bytes),
        AxumMessage::Close(_) => return Ok(None),
    };
    let header = encode_header(kind, bytes.len())?;
    let mut out = Vec::with_capacity(HEADER_BYTES + bytes.len());
    out.extend_from_slice(&header);
    out.extend_from_slice(bytes);
    Ok(Some(out))
}

pub(crate) fn decode_client_ws_message(bytes: &[u8]) -> Result<AxumMessage> {
    ensure!(
        bytes.len() >= HEADER_BYTES,
        "client gateway frame too short"
    );
    let mut hdr = [0u8; HEADER_BYTES];
    hdr.copy_from_slice(&bytes[..HEADER_BYTES]);
    let header = decode_header(hdr)?;
    let payload = &bytes[HEADER_BYTES..];
    ensure!(
        payload.len() == header.payload_len(),
        "client gateway frame length mismatch"
    );
    let kind = header
        .kind()
        .map_err(|_| anyhow!("unknown client gateway frame kind"))?;
    Ok(match kind {
        FrameKind::Binary => AxumMessage::Binary(payload.to_vec().into()),
        FrameKind::Text => AxumMessage::Text(String::from_utf8(payload.to_vec())?.into()),
        FrameKind::Ping => AxumMessage::Ping(payload.to_vec().into()),
        FrameKind::Pong => AxumMessage::Pong(payload.to_vec().into()),
    })
}

/// Cleanup hook executed on stream close or drop so `streams` maps never leak.
type StreamCleanup = Box<dyn FnOnce() + Send>;

/// Bidirectional stream adapter used by `client::ClientSocket::Gateway`.
pub struct GatewayClientStream {
    stream_id: u32,
    tx: mpsc::Sender<Vec<u8>>,
    rx: mpsc::Receiver<Option<Vec<u8>>>,
    cleanup: Option<StreamCleanup>,
    closed: bool,
}

impl GatewayClientStream {
    fn close_local(&mut self) {
        if !self.closed {
            self.closed = true;
            if let Some(cleanup) = self.cleanup.take() {
                cleanup();
            }
            if let Ok(frame) = encode_frame(KIND_CLOSE, self.stream_id, b"") {
                let _ = self.tx.try_send(frame);
            }
        }
    }

    pub(crate) async fn next(&mut self) -> Option<Result<AxumMessage>> {
        if self.closed {
            return None;
        }
        match self.rx.recv().await {
            Some(Some(bytes)) => Some(decode_client_ws_message(&bytes)),
            Some(None) | None => {
                self.closed = true;
                if let Some(cleanup) = self.cleanup.take() {
                    cleanup();
                }
                None
            }
        }
    }

    pub(crate) async fn send(&mut self, msg: AxumMessage) -> Result<()> {
        if self.closed {
            bail!("gateway client stream closed");
        }
        match encode_client_ws_message(&msg)? {
            Some(payload) => {
                let frame = encode_frame(KIND_DATA, self.stream_id, &payload)?;
                self.tx
                    .send(frame)
                    .await
                    .map_err(|_| anyhow!("gateway connection closed"))
            }
            None => {
                self.close_local();
                Ok(())
            }
        }
    }
}

impl Drop for GatewayClientStream {
    fn drop(&mut self) {
        self.close_local();
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

enum HubRoute {
    LocalClient {
        tx: mpsc::Sender<Option<Vec<u8>>>,
        #[allow(dead_code)]
        permit: tokio::sync::OwnedSemaphorePermit,
    },
    Peer {
        peer: Weak<AttachedPeer>,
        peer_tx: mpsc::Sender<Vec<u8>>,
        peer_stream_id: u32,
        #[allow(dead_code)]
        permit: tokio::sync::OwnedSemaphorePermit,
        join: Option<join::JoinBudget>,
    },
}

struct AttachedPeer {
    conn_id: u64,
    ip: IpAddr,
    tx: mpsc::Sender<Vec<u8>>,
    next_stream_id: AtomicU32,
    pending_mcp: Mutex<HashMap<u32, oneshot::Sender<Result<Value>>>>,
    streams: Mutex<HashMap<u32, HubRoute>>,
    last_discover: Mutex<Option<Instant>>,
    shutdown: Mutex<Option<oneshot::Sender<()>>>,
}

impl AttachedPeer {
    fn new(
        conn_id: u64,
        tx: mpsc::Sender<Vec<u8>>,
        shutdown: oneshot::Sender<()>,
        ip: IpAddr,
    ) -> Self {
        Self {
            conn_id,
            ip,
            tx,
            // Gateway-allocated stream IDs are odd (1, 3, 5, ...).
            next_stream_id: AtomicU32::new(1),
            pending_mcp: Mutex::new(HashMap::new()),
            streams: Mutex::new(HashMap::new()),
            last_discover: Mutex::new(None),
            shutdown: Mutex::new(Some(shutdown)),
        }
    }

    fn alloc_stream_id(&self) -> u32 {
        self.next_stream_id.fetch_add(2, Ordering::Relaxed)
    }

    fn kick(&self) {
        if let Some(tx) = self.shutdown.lock().expect("shutdown").take() {
            let _ = tx.send(());
        }
    }

    fn fail_all(&self) {
        let pending = std::mem::take(&mut *self.pending_mcp.lock().expect("pending_mcp"));
        for (_, waiter) in pending {
            let _ = waiter.send(Err(anyhow!("attached node disconnected")));
        }
        let routes = std::mem::take(&mut *self.streams.lock().expect("streams"));
        for (_, route) in routes {
            match route {
                HubRoute::LocalClient { tx, .. } => {
                    let _ = tx.try_send(None);
                }
                HubRoute::Peer {
                    peer,
                    peer_tx,
                    peer_stream_id,
                    ..
                } => {
                    if let Some(other) = peer.upgrade() {
                        other
                            .streams
                            .lock()
                            .expect("streams")
                            .remove(&peer_stream_id);
                    }
                    if let Ok(frame) =
                        encode_frame(KIND_CLOSE, peer_stream_id, b"peer_disconnected")
                    {
                        let _ = peer_tx.try_send(frame);
                    }
                }
            }
        }
    }
}

/// Pure in-memory registry and frame router on a public forwarding gateway Node.
pub struct GatewayHub {
    attached: RwLock<HashMap<String, Arc<AttachedPeer>>>,
    per_ip: Mutex<HashMap<IpAddr, usize>>,
    next_conn_id: AtomicU64,
    active_streams: Arc<Semaphore>,
    joins: join::JoinGate,
}

impl Default for GatewayHub {
    fn default() -> Self {
        Self {
            attached: RwLock::new(HashMap::new()),
            per_ip: Mutex::new(HashMap::new()),
            next_conn_id: AtomicU64::new(1),
            active_streams: Arc::new(Semaphore::new(MAX_GATEWAY_STREAMS)),
            joins: Default::default(),
        }
    }
}

struct IpGuard<'a> {
    map: &'a Mutex<HashMap<IpAddr, usize>>,
    ip: IpAddr,
}

impl Drop for IpGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self.map.lock().expect("per_ip");
        if let Some(count) = guard.get_mut(&self.ip) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                guard.remove(&self.ip);
            }
        }
    }
}

struct PeerGuard<'a> {
    hub: &'a GatewayHub,
    device_id: String,
    conn_id: u64,
}

impl Drop for PeerGuard<'_> {
    fn drop(&mut self) {
        let removed = {
            let mut attached = self.hub.attached.write().expect("attached");
            if attached
                .get(&self.device_id)
                .is_some_and(|peer| peer.conn_id == self.conn_id)
            {
                attached.remove(&self.device_id)
            } else {
                None
            }
        };
        if let Some(peer) = removed {
            peer.fail_all();
        }
    }
}

struct PendingMcpGuard<'a> {
    peer: &'a AttachedPeer,
    stream_id: u32,
}

impl Drop for PendingMcpGuard<'_> {
    fn drop(&mut self) {
        self.peer
            .pending_mcp
            .lock()
            .expect("pending_mcp")
            .remove(&self.stream_id);
    }
}

impl GatewayHub {
    pub fn is_attached(&self, device_id: &str) -> bool {
        self.attached
            .read()
            .expect("attached")
            .contains_key(device_id)
    }

    pub fn attached_count(&self) -> usize {
        self.attached.read().expect("attached").len()
    }

    #[cfg(test)]
    pub(crate) fn peer_stream_count(&self, device_id: &str) -> usize {
        self.attached
            .read()
            .expect("attached")
            .get(device_id)
            .map(|peer| peer.streams.lock().expect("streams").len())
            .unwrap_or(0)
    }

    /// Sends one MCP/OAuth RPC request to an attached Node and awaits its JSON response.
    ///
    /// Returns `(result, sent)` so callers only fall back to another transport when `sent == false`.
    pub async fn forward_mcp(
        &self,
        target: &str,
        request: &Value,
        timeout: Duration,
    ) -> (Result<Value>, bool) {
        let peer = match self.attached.read().expect("attached").get(target).cloned() {
            Some(peer) => peer,
            None => return (Err(anyhow!("target node is not attached")), false),
        };
        let stream_id = peer.alloc_stream_id();
        let payload = match serde_json::to_vec(request) {
            Ok(bytes) => bytes,
            Err(error) => return (Err(error.into()), false),
        };
        let frame = match encode_frame(KIND_OPEN_MCP, stream_id, &payload) {
            Ok(frame) => frame,
            Err(error) => return (Err(error), false),
        };
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = peer.pending_mcp.lock().expect("pending_mcp");
            if pending.len() >= MAX_STREAMS_PER_NODE {
                return (
                    Err(anyhow!("target node has too many pending MCP requests")),
                    false,
                );
            }
            pending.insert(stream_id, tx);
        }
        let _guard = PendingMcpGuard {
            peer: &peer,
            stream_id,
        };
        if peer.tx.send(frame).await.is_err() {
            return (
                Err(anyhow!("attached node disconnected before send")),
                false,
            );
        }
        let result = match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(error))) => Err(error),
            Ok(Err(_)) => Err(Unanswered::error(
                "attached node disconnected after send".into(),
            )),
            Err(_) => Err(Unanswered::error("forwarded MCP request timed out".into())),
        };
        (result, true)
    }

    /// Opens a relayed `/api/client` stream to an attached Node.
    pub async fn open_client(&self, target: &str) -> Result<GatewayClientStream> {
        let peer = self
            .attached
            .read()
            .expect("attached")
            .get(target)
            .cloned()
            .context("target node is not attached")?;
        let permit = self
            .active_streams
            .clone()
            .try_acquire_owned()
            .map_err(|_| anyhow!("gateway stream capacity reached"))?;
        let stream_id = peer.alloc_stream_id();
        let (in_tx, in_rx) = mpsc::channel(STREAM_QUEUE_DEPTH);
        {
            let mut streams = peer.streams.lock().expect("streams");
            ensure!(
                streams.len() < MAX_STREAMS_PER_NODE,
                "target node has too many relayed streams"
            );
            streams.insert(stream_id, HubRoute::LocalClient { tx: in_tx, permit });
        }
        let frame = encode_frame(KIND_OPEN_CLIENT, stream_id, b"")?;
        if peer.tx.send(frame).await.is_err() {
            peer.streams.lock().expect("streams").remove(&stream_id);
            bail!("attached node disconnected");
        }
        let weak_peer = Arc::downgrade(&peer);
        let cleanup: StreamCleanup = Box::new(move || {
            if let Some(peer) = weak_peer.upgrade() {
                peer.streams.lock().expect("streams").remove(&stream_id);
            }
        });
        Ok(GatewayClientStream {
            stream_id,
            tx: peer.tx.clone(),
            rx: in_rx,
            cleanup: Some(cleanup),
            closed: false,
        })
    }

    /// Accepts an outbound WebSocket attach from a personal Node.
    pub async fn serve_attach(&self, node: Arc<Runtime>, socket: WebSocket, ip: IpAddr) {
        if let Err(error) = self.serve_attach_inner(node, socket, ip).await {
            tracing::debug!(event = "gateway.attach_closed", %ip, %error);
        }
    }

    async fn serve_attach_inner(
        &self,
        node: Arc<Runtime>,
        socket: WebSocket,
        ip: IpAddr,
    ) -> Result<()> {
        {
            let mut counts = self.per_ip.lock().expect("per_ip");
            let count = counts.entry(ip).or_default();
            ensure!(
                *count < MAX_ATTACH_PER_IP,
                "too many gateway attaches from this IP"
            );
            *count += 1;
        }
        let _ip_guard = IpGuard {
            map: &self.per_ip,
            ip,
        };

        let gateway_id = node.identity.device_id()?;
        let (mut ws_tx, mut ws_rx) = socket.split();

        let mut nonce_bytes = [0u8; 32];
        OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = URL_SAFE_NO_PAD.encode(nonce_bytes);
        let challenge = serde_json::to_string(&ChallengeMsg {
            kind: "challenge".into(),
            gateway_id: gateway_id.clone(),
            nonce: nonce.clone(),
        })?;
        tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            ws_tx.send(AxumMessage::Text(challenge.into())),
        )
        .await
        .context("challenge send timed out")??;

        let register_frame = tokio::time::timeout(HANDSHAKE_TIMEOUT, ws_rx.next())
            .await
            .context("register frame timed out")?
            .context("peer disconnected before register")??;
        let AxumMessage::Text(register_text) = register_frame else {
            bail!("register frame must be JSON text");
        };
        ensure!(
            register_text.len() <= MAX_HANDSHAKE_BYTES,
            "register frame too large"
        );
        let reg: RegisterMsg =
            serde_json::from_str(&register_text).context("invalid register JSON")?;
        ensure!(reg.kind == "register", "unexpected handshake message");
        vibeface_secure::validate_device_id(&reg.device_id).map_err(|e| anyhow!("{e}"))?;
        ensure!(
            reg.device_id != gateway_id,
            "gateway does not attach to itself"
        );
        ensure!(
            now_ms().abs_diff(reg.ts_ms) <= CLOCK_SKEW_MS,
            "attach timestamp outside allowed clock skew"
        );
        let msg = attach_signing_bytes(&gateway_id, &nonce, reg.ts_ms);
        vibeface_secure::verify_message(&reg.device_id, &msg, &reg.sig)
            .map_err(|e| anyhow!("{e}"))?;

        let device_id = reg.device_id;
        let conn_id = self.next_conn_id.fetch_add(1, Ordering::Relaxed);
        let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(128);
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel();
        let peer = Arc::new(AttachedPeer::new(conn_id, out_tx, shutdown_tx, ip));

        let evicted = {
            let mut attached = self.attached.write().expect("attached");
            if !attached.contains_key(&device_id) && attached.len() >= MAX_ATTACHED_NODES {
                bail!("gateway attach capacity reached");
            }
            attached.insert(device_id.clone(), peer.clone())
        };
        if let Some(old) = evicted {
            old.kick();
            old.fail_all();
        }
        let _peer_guard = PeerGuard {
            hub: self,
            device_id: device_id.clone(),
            conn_id,
        };

        let ack = serde_json::to_string(&RegisteredMsg {
            kind: "registered".into(),
            device_id: device_id.clone(),
        })?;
        tokio::time::timeout(HANDSHAKE_TIMEOUT, ws_tx.send(AxumMessage::Text(ack.into())))
            .await
            .context("registered ack send timed out")??;
        tracing::info!(event = "gateway.node_attached", peer = %device_id);

        let _writer = AbortOnDrop(tokio::spawn(async move {
            let mut ping = tokio::time::interval(KEEPALIVE_INTERVAL);
            ping.tick().await;
            loop {
                tokio::select! {
                    biased;
                    frame = out_rx.recv() => match frame {
                        Some(bytes) => {
                            if !matches!(
                                tokio::time::timeout(
                                    WS_SEND_TIMEOUT,
                                    ws_tx.send(AxumMessage::Binary(bytes.into())),
                                )
                                .await,
                                Ok(Ok(()))
                            ) {
                                return;
                            }
                        }
                        None => {
                            let _ = tokio::time::timeout(
                                WS_SEND_TIMEOUT,
                                ws_tx.send(AxumMessage::Close(None)),
                            )
                            .await;
                            return;
                        }
                    },
                    _ = ping.tick() => {
                        if !matches!(
                            tokio::time::timeout(
                                WS_SEND_TIMEOUT,
                                ws_tx.send(AxumMessage::Ping(Vec::new().into())),
                            )
                            .await,
                            Ok(Ok(()))
                        ) {
                            return;
                        }
                    }
                }
            }
        }));

        let result: Result<()> = loop {
            tokio::select! {
                _ = &mut shutdown_rx => break Ok(()),
                next = tokio::time::timeout(IDLE_TIMEOUT, ws_rx.next()) => {
                    match next {
                        Err(_) => break Err(anyhow!("attached node idle timeout")),
                        Ok(None) => break Ok(()),
                        Ok(Some(Err(error))) => break Err(error.into()),
                        Ok(Some(Ok(AxumMessage::Close(_)))) => break Ok(()),
                        Ok(Some(Ok(AxumMessage::Ping(_) | AxumMessage::Pong(_)))) => continue,
                        Ok(Some(Ok(AxumMessage::Binary(bytes)))) => {
                            if let Err(error) = self.handle_peer_frame(&device_id, &peer, &bytes) {
                                tracing::debug!(event = "gateway.frame_error", peer = %device_id, %error);
                            }
                        }
                        Ok(Some(Ok(AxumMessage::Text(_)))) => {
                            break Err(anyhow!("unexpected text frame after registration"));
                        }
                    }
                }
            }
        };

        drop(_writer);
        peer.fail_all();
        result
    }

    fn handle_peer_frame(
        &self,
        source_id: &str,
        source: &Arc<AttachedPeer>,
        bytes: &[u8],
    ) -> Result<()> {
        let (kind, stream_id, payload) = decode_frame(bytes)?;
        match kind {
            KIND_MCP_RESP => {
                if let Some(waiter) = source
                    .pending_mcp
                    .lock()
                    .expect("pending_mcp")
                    .remove(&stream_id)
                {
                    let parsed = serde_json::from_slice::<Value>(payload)
                        .context("invalid MCP forward response JSON");
                    let _ = waiter.send(parsed);
                }
            }
            KIND_DATA => {
                let mut within_budget = true;
                let route = {
                    let mut streams = source.streams.lock().expect("streams");
                    match streams.get_mut(&stream_id) {
                        Some(HubRoute::LocalClient { tx, .. }) => Some((Some(tx.clone()), None)),
                        Some(HubRoute::Peer {
                            peer,
                            peer_tx,
                            peer_stream_id,
                            join,
                            ..
                        }) => {
                            within_budget = join.as_mut().is_none_or(|b| b.charge(payload.len()));
                            Some((None, Some((peer.clone(), peer_tx.clone(), *peer_stream_id))))
                        }
                        None => None,
                    }
                };
                if let Some((Some(tx), _)) = route {
                    if tx.try_send(Some(payload.to_vec())).is_err() {
                        source.streams.lock().expect("streams").remove(&stream_id);
                        let _ = tx.try_send(None);
                        if let Ok(close) = encode_frame(KIND_CLOSE, stream_id, b"backpressure") {
                            let _ = source.tx.try_send(close);
                        }
                    }
                } else if let Some((_, Some((other_weak, peer_tx, peer_stream_id)))) = route {
                    let reason: &[u8] = if within_budget {
                        b"backpressure"
                    } else {
                        b"join_too_large"
                    };
                    if !within_budget
                        || peer_tx
                            .try_send(encode_frame(KIND_DATA, peer_stream_id, payload)?)
                            .is_err()
                    {
                        source.streams.lock().expect("streams").remove(&stream_id);
                        if let Some(other) = other_weak.upgrade() {
                            other
                                .streams
                                .lock()
                                .expect("streams")
                                .remove(&peer_stream_id);
                        }
                        if let Ok(close) = encode_frame(KIND_CLOSE, stream_id, reason) {
                            let _ = source.tx.try_send(close);
                        }
                        if let Ok(close) = encode_frame(KIND_CLOSE, peer_stream_id, reason) {
                            let _ = peer_tx.try_send(close);
                        }
                    }
                }
            }
            KIND_CLOSE => {
                let removed = source.streams.lock().expect("streams").remove(&stream_id);
                if let Some(route) = removed {
                    match route {
                        HubRoute::LocalClient { tx, .. } => {
                            let _ = tx.try_send(None);
                        }
                        HubRoute::Peer {
                            peer,
                            peer_tx,
                            peer_stream_id,
                            ..
                        } => {
                            if let Some(other) = peer.upgrade() {
                                other
                                    .streams
                                    .lock()
                                    .expect("streams")
                                    .remove(&peer_stream_id);
                            }
                            if let Ok(frame) = encode_frame(KIND_CLOSE, peer_stream_id, payload) {
                                let _ = peer_tx.try_send(frame);
                            }
                        }
                    }
                }
            }
            KIND_OPEN_PEER => {
                if stream_id == 0 || stream_id % 2 != 0 {
                    let _ = source.tx.try_send(encode_frame(
                        KIND_CLOSE,
                        stream_id,
                        b"invalid_stream_id",
                    )?);
                    return Ok(());
                }
                let (target_id, alpn) = match decode_open_peer(payload) {
                    Ok(parsed) => parsed,
                    Err(_) => {
                        let _ = source.tx.try_send(encode_frame(
                            KIND_CLOSE,
                            stream_id,
                            b"invalid_open_peer",
                        )?);
                        return Ok(());
                    }
                };
                if target_id == source_id {
                    let _ =
                        source
                            .tx
                            .try_send(encode_frame(KIND_CLOSE, stream_id, b"self_target")?);
                    return Ok(());
                }
                let joining = alpn == net::JOIN;
                if joining && !self.joins.admit_address(source.ip, Instant::now()) {
                    let _ =
                        source
                            .tx
                            .try_send(encode_frame(KIND_CLOSE, stream_id, b"join_limited")?);
                    return Ok(());
                }
                let target = self
                    .attached
                    .read()
                    .expect("attached")
                    .get(&target_id)
                    .cloned();
                let Some(target) = target else {
                    let _ =
                        source
                            .tx
                            .try_send(encode_frame(KIND_CLOSE, stream_id, b"target_offline")?);
                    return Ok(());
                };
                let (Ok(permit_a), Ok(permit_b)) = (
                    self.active_streams.clone().try_acquire_owned(),
                    self.active_streams.clone().try_acquire_owned(),
                ) else {
                    let _ =
                        source
                            .tx
                            .try_send(encode_frame(KIND_CLOSE, stream_id, b"gateway_busy")?);
                    return Ok(());
                };
                let budgets = if joining {
                    match self.joins.open(&target_id, Instant::now()) {
                        Ok(budgets) => Some(budgets),
                        Err(reason) => {
                            let _ = source
                                .tx
                                .try_send(encode_frame(KIND_CLOSE, stream_id, reason)?);
                            return Ok(());
                        }
                    }
                } else {
                    None
                };
                let target_stream_id = target.alloc_stream_id();
                // Lock in ascending conn_id order to prevent AB/BA deadlock on concurrent A<->B opens.
                let inserted = if source.conn_id < target.conn_id {
                    let mut src_streams = source.streams.lock().expect("streams");
                    let mut dst_streams = target.streams.lock().expect("streams");
                    insert_peer_pair(
                        &mut src_streams,
                        &mut dst_streams,
                        stream_id,
                        target_stream_id,
                        source,
                        &target,
                        permit_a,
                        permit_b,
                        budgets,
                    )
                } else {
                    let mut dst_streams = target.streams.lock().expect("streams");
                    let mut src_streams = source.streams.lock().expect("streams");
                    insert_peer_pair(
                        &mut src_streams,
                        &mut dst_streams,
                        stream_id,
                        target_stream_id,
                        source,
                        &target,
                        permit_a,
                        permit_b,
                        budgets,
                    )
                };
                if let Err(reason) = inserted {
                    let _ = source
                        .tx
                        .try_send(encode_frame(KIND_CLOSE, stream_id, reason)?);
                    return Ok(());
                }
                let open_payload = encode_open_peer(source_id, alpn)?;
                let open_frame = encode_frame(KIND_OPEN_PEER, target_stream_id, &open_payload)?;
                if target.tx.try_send(open_frame).is_err() {
                    if source.conn_id < target.conn_id {
                        source.streams.lock().expect("streams").remove(&stream_id);
                        target
                            .streams
                            .lock()
                            .expect("streams")
                            .remove(&target_stream_id);
                    } else {
                        target
                            .streams
                            .lock()
                            .expect("streams")
                            .remove(&target_stream_id);
                        source.streams.lock().expect("streams").remove(&stream_id);
                    }
                    let _ =
                        source
                            .tx
                            .try_send(encode_frame(KIND_CLOSE, stream_id, b"target_offline")?);
                } else if joining {
                    join::expire(source, stream_id, &target, target_stream_id);
                }
            }
            KIND_DISCOVER_REQ => {
                {
                    let mut last = source.last_discover.lock().expect("last_discover");
                    let now = Instant::now();
                    if last.is_some_and(|prev| now.duration_since(prev) < DISCOVER_MIN_GAP) {
                        let resp = serde_json::to_vec(&DiscoverReply { online: vec![] })?;
                        let _ =
                            source
                                .tx
                                .try_send(encode_frame(KIND_DISCOVER_RESP, stream_id, &resp)?);
                        return Ok(());
                    }
                    *last = Some(now);
                }
                let req: DiscoverReq = serde_json::from_slice(payload)?;
                let attached = self.attached.read().expect("attached");
                let online: Vec<String> = req
                    .device_ids
                    .into_iter()
                    .take(MAX_DISCOVER_IDS)
                    .filter(|id| attached.contains_key(id))
                    .collect();
                drop(attached);
                let resp = serde_json::to_vec(&DiscoverReply { online })?;
                let _ = source
                    .tx
                    .try_send(encode_frame(KIND_DISCOVER_RESP, stream_id, &resp)?);
            }
            _ => bail!("unknown gateway frame kind {kind}"),
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn insert_peer_pair(
    src_streams: &mut HashMap<u32, HubRoute>,
    dst_streams: &mut HashMap<u32, HubRoute>,
    src_stream_id: u32,
    dst_stream_id: u32,
    source: &Arc<AttachedPeer>,
    target: &Arc<AttachedPeer>,
    permit_a: tokio::sync::OwnedSemaphorePermit,
    permit_b: tokio::sync::OwnedSemaphorePermit,
    budgets: Option<(join::JoinBudget, join::JoinBudget)>,
) -> std::result::Result<(), &'static [u8]> {
    if src_streams.contains_key(&src_stream_id) || dst_streams.contains_key(&dst_stream_id) {
        return Err(b"duplicate_stream_id");
    }
    if src_streams.len() >= MAX_STREAMS_PER_NODE || dst_streams.len() >= MAX_STREAMS_PER_NODE {
        return Err(b"stream_limit");
    }
    if budgets.is_some()
        && (join::join_streams(src_streams) >= join::MAX_JOIN_STREAMS_PER_NODE
            || join::join_streams(dst_streams) >= join::MAX_JOIN_STREAMS_PER_NODE)
    {
        return Err(b"join_busy");
    }
    let (src_join, dst_join) = budgets.unzip();
    src_streams.insert(
        src_stream_id,
        HubRoute::Peer {
            peer: Arc::downgrade(target),
            peer_tx: target.tx.clone(),
            peer_stream_id: dst_stream_id,
            permit: permit_a,
            join: src_join,
        },
    );
    dst_streams.insert(
        dst_stream_id,
        HubRoute::Peer {
            peer: Arc::downgrade(source),
            peer_tx: source.tx.clone(),
            peer_stream_id: src_stream_id,
            permit: permit_b,
            join: dst_join,
        },
    );
    Ok(())
}

struct ClientConn {
    tx: mpsc::Sender<Vec<u8>>,
    next_stream_id: AtomicU32,
    pending_discover: Mutex<HashMap<u32, oneshot::Sender<Result<DiscoverReply>>>>,
    streams: Mutex<HashMap<u32, mpsc::Sender<Option<Vec<u8>>>>>,
    inbound_peer_counts: Mutex<HashMap<String, usize>>,
    /// Inbound join streams and the device each came from.
    inbound_joins: Mutex<HashMap<u32, String>>,
}

impl ClientConn {
    fn new(tx: mpsc::Sender<Vec<u8>>) -> Self {
        Self {
            tx,
            // Client-allocated stream IDs are even (2, 4, 6, ...).
            next_stream_id: AtomicU32::new(2),
            pending_discover: Mutex::new(HashMap::new()),
            streams: Mutex::new(HashMap::new()),
            inbound_peer_counts: Mutex::new(HashMap::new()),
            inbound_joins: Mutex::new(HashMap::new()),
        }
    }

    fn alloc_stream_id(&self) -> u32 {
        self.next_stream_id.fetch_add(2, Ordering::Relaxed)
    }

    fn fail_all(&self) {
        let pending = std::mem::take(&mut *self.pending_discover.lock().expect("pending_discover"));
        for (_, waiter) in pending {
            let _ = waiter.send(Err(anyhow!("gateway disconnected")));
        }
        let streams = std::mem::take(&mut *self.streams.lock().expect("streams"));
        for (_, tx) in streams {
            let _ = tx.try_send(None);
        }
    }
}

struct ClientStreamGuard {
    conn: Arc<ClientConn>,
    stream_id: u32,
    source_id: Option<String>,
}

impl Drop for ClientStreamGuard {
    fn drop(&mut self) {
        self.conn
            .streams
            .lock()
            .expect("streams")
            .remove(&self.stream_id);
        if let Some(source_id) = &self.source_id {
            self.conn
                .inbound_joins
                .lock()
                .expect("inbound_joins")
                .remove(&self.stream_id);
            let mut counts = self
                .conn
                .inbound_peer_counts
                .lock()
                .expect("inbound_peer_counts");
            if let Some(count) = counts.get_mut(source_id) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    counts.remove(source_id);
                }
            }
        }
        if let Ok(close) = encode_frame(KIND_CLOSE, self.stream_id, b"") {
            let _ = self.conn.tx.try_send(close);
        }
    }
}

struct PendingDiscoverGuard<'a> {
    conn: &'a ClientConn,
    stream_id: u32,
}

impl Drop for PendingDiscoverGuard<'_> {
    fn drop(&mut self) {
        self.conn
            .pending_discover
            .lock()
            .expect("pending_discover")
            .remove(&self.stream_id);
    }
}

/// Outbound connection from a personal Node to its configured official or self-hosted gateway.
#[derive(Default)]
pub struct GatewayClient {
    conn: RwLock<Option<Arc<ClientConn>>>,
    gateway_url: RwLock<Option<String>>,
}

impl GatewayClient {
    pub fn is_connected(&self) -> bool {
        self.conn.read().expect("conn").is_some()
    }

    pub fn gateway_url(&self) -> Option<String> {
        self.gateway_url.read().expect("gateway_url").clone()
    }

    #[cfg(test)]
    pub(crate) fn stream_count(&self) -> usize {
        self.conn
            .read()
            .expect("conn")
            .as_ref()
            .map(|c| c.streams.lock().expect("streams").len())
            .unwrap_or(0)
    }

    /// Queries which member device IDs are currently attached to the gateway.
    pub async fn discover(&self, device_ids: &[String]) -> Result<DiscoverReply> {
        let conn = self
            .conn
            .read()
            .expect("conn")
            .clone()
            .context("gateway not connected")?;
        let stream_id = conn.alloc_stream_id();
        let ids: Vec<String> = device_ids.iter().take(MAX_DISCOVER_IDS).cloned().collect();
        let payload = serde_json::to_vec(&DiscoverReq { device_ids: ids })?;
        let frame = encode_frame(KIND_DISCOVER_REQ, stream_id, &payload)?;
        let (tx, rx) = oneshot::channel();
        conn.pending_discover
            .lock()
            .expect("pending_discover")
            .insert(stream_id, tx);
        let _guard = PendingDiscoverGuard {
            conn: &conn,
            stream_id,
        };
        if conn.tx.send(frame).await.is_err() {
            bail!("gateway disconnected");
        }
        tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .context("gateway discover timed out")?
            .context("gateway disconnected")?
    }

    /// Sends one end-to-end encrypted (`Noise_XX`) `SYNC`, `RPC` or `JOIN` request through the gateway.
    ///
    /// Returns `(result, sent)` so callers only fall back to another transport when `sent == false`.
    pub async fn peer_request(
        &self,
        identity: &crate::crypto::LocalIdentity,
        target: &str,
        alpn: &'static [u8],
        request: &Value,
        timeout: Duration,
    ) -> (Result<Value>, bool) {
        let Some(conn) = self.conn.read().expect("conn").clone() else {
            return (Err(anyhow!("gateway not connected")), false);
        };
        let stream_id = conn.alloc_stream_id();
        let (in_tx, mut in_rx) = mpsc::channel(STREAM_QUEUE_DEPTH);
        {
            let mut streams = conn.streams.lock().expect("streams");
            if streams.len() >= MAX_STREAMS_PER_NODE {
                return (
                    Err(anyhow!("too many outbound gateway peer streams")),
                    false,
                );
            }
            streams.insert(stream_id, in_tx);
        }
        // RAII guard ensures outer timeouts/cancellations always clean up `conn.streams` & send CLOSE.
        let _guard = ClientStreamGuard {
            conn: conn.clone(),
            stream_id,
            source_id: None,
        };
        let mut sent = false;
        let result = tokio::time::timeout(timeout, async {
            let open_payload = encode_open_peer(target, alpn)?;
            conn.tx
                .send(encode_frame(KIND_OPEN_PEER, stream_id, &open_payload)?)
                .await
                .map_err(|_| anyhow!("gateway disconnected"))?;

            let prologue = peer_noise_prologue(alpn);
            let mut hs: Handshake = identity
                .handshake(true, Some(target.to_owned()), &prologue)
                .map_err(|e| anyhow!("{e}"))?;
            let m1 = hs.write(&[]).map_err(|e| anyhow!("{e}"))?;
            conn.tx
                .send(encode_frame(KIND_DATA, stream_id, &m1)?)
                .await
                .map_err(|_| anyhow!("gateway disconnected"))?;
            let m2 = recv_stream_bytes(&mut in_rx, "target_offline or gateway closed").await?;
            let _ = hs.read(&m2).map_err(|e| anyhow!("{e}"))?;
            let m3 = hs.write(&[]).map_err(|e| anyhow!("{e}"))?;
            conn.tx
                .send(encode_frame(KIND_DATA, stream_id, &m3)?)
                .await
                .map_err(|_| anyhow!("gateway disconnected"))?;
            let mut channel = hs.finish().map_err(|e| anyhow!("{e}"))?;

            let plaintext = serde_json::to_vec(request)?;
            let records = channel
                .seal_message(&plaintext)
                .map_err(|e| anyhow!("{e}"))?;
            sent = true;
            for rec in records {
                conn.tx
                    .send(encode_frame(KIND_DATA, stream_id, &rec)?)
                    .await
                    .map_err(|_| Unanswered::error("gateway disconnected after send".into()))?;
            }
            let response_bytes = read_noise_message(&mut channel, &mut in_rx)
                .await
                .map_err(|e| Unanswered::error(format!("peer disconnected after send: {e}")))?;
            let reply: Value = serde_json::from_slice(&response_bytes)
                .context("invalid peer JSON response over gateway")?;
            net::check_peer_reply(&reply)?;
            reply
                .get("result")
                .cloned()
                .context("gateway peer result missing")
        })
        .await;

        match result {
            Ok(Ok(value)) => (Ok(value), true),
            Ok(Err(error)) => (Err(error), sent),
            Err(_) => (
                Err(if sent {
                    Unanswered::error("peer response timed out over gateway".into())
                } else {
                    anyhow!("peer did not answer over gateway in time")
                }),
                sent,
            ),
        }
    }

    /// Runs the persistent outbound attach loop with exponential reconnect backoff.
    pub async fn run_loop(self: Arc<Self>, node: Arc<Runtime>, gateway_origin: String) {
        let ws_url = match build_ws_url(&gateway_origin) {
            Ok(url) => url,
            Err(error) => {
                tracing::warn!(event = "gateway.invalid_url", url = %gateway_origin, %error);
                return;
            }
        };
        *self.gateway_url.write().expect("gateway_url") = Some(gateway_origin);
        let mut delay = None;
        loop {
            let mut attached = None;
            if let Err(error) = self.run_once(&node, &ws_url, &mut attached).await {
                tracing::debug!(event = "gateway.attach_retry", url = %ws_url, %error, "outbound gateway attach retrying");
            }
            *self.conn.write().expect("conn") = None;
            let wait = reconnect_delay(delay, attached.map(|at: Instant| at.elapsed()));
            delay = Some(wait);
            tokio::time::sleep(wait).await;
        }
    }

    /// `attached` is set once the gateway registered this Node.
    async fn run_once(
        &self,
        node: &Arc<Runtime>,
        ws_url: &str,
        attached: &mut Option<Instant>,
    ) -> Result<()> {
        let ws_config = WebSocketConfig::default()
            .max_frame_size(Some(MAX_FRAME_BYTES + 16))
            .max_message_size(Some(MAX_FRAME_BYTES + 16));
        let (ws, _) = tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            tokio_tungstenite::connect_async_with_config(ws_url, Some(ws_config), false),
        )
        .await
        .context("gateway connect timed out")??;
        let (mut ws_tx, mut ws_rx) = ws.split();

        let challenge_msg = tokio::time::timeout(HANDSHAKE_TIMEOUT, ws_rx.next())
            .await
            .context("gateway challenge timed out")?
            .context("gateway closed before challenge")??;
        let TungMessage::Text(challenge_text) = challenge_msg else {
            bail!("gateway challenge must be text JSON");
        };
        let challenge: ChallengeMsg =
            serde_json::from_str(&challenge_text).context("invalid gateway challenge")?;
        ensure!(challenge.kind == "challenge", "unexpected gateway message");
        vibeface_secure::validate_device_id(&challenge.gateway_id).map_err(|e| anyhow!("{e}"))?;

        let device_id = node.identity.device_id()?;
        let ts_ms = now_ms();
        let signing = attach_signing_bytes(&challenge.gateway_id, &challenge.nonce, ts_ms);
        let sec_id = vibeface_secure::Identity::from_secret_hex(&node.identity.secret_key_hex)
            .map_err(|e| anyhow!("{e}"))?;
        let sig = sec_id.sign_message(&signing);
        let register = serde_json::to_string(&RegisterMsg {
            kind: "register".into(),
            device_id: device_id.clone(),
            ts_ms,
            sig,
        })?;
        tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            ws_tx.send(TungMessage::Text(register.into())),
        )
        .await
        .context("gateway register send timed out")??;

        let ack_msg = tokio::time::timeout(HANDSHAKE_TIMEOUT, ws_rx.next())
            .await
            .context("gateway ack timed out")?
            .context("gateway closed before ack")??;
        let TungMessage::Text(ack_text) = ack_msg else {
            bail!("gateway ack must be text JSON");
        };
        let ack: RegisteredMsg = serde_json::from_str(&ack_text).context("invalid gateway ack")?;
        ensure!(
            ack.kind == "registered" && ack.device_id == device_id,
            "gateway registration rejected"
        );

        let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(128);
        let conn = Arc::new(ClientConn::new(out_tx.clone()));
        *self.conn.write().expect("conn") = Some(conn.clone());
        *attached = Some(Instant::now());
        tracing::info!(event = "gateway.attached", url = %ws_url, gateway = %challenge.gateway_id);
        node.wake_sync_all();

        let _writer = AbortOnDrop(tokio::spawn(async move {
            let mut ping = tokio::time::interval(KEEPALIVE_INTERVAL);
            ping.tick().await;
            loop {
                tokio::select! {
                    biased;
                    frame = out_rx.recv() => match frame {
                        Some(bytes) => {
                            if !matches!(
                                tokio::time::timeout(
                                    WS_SEND_TIMEOUT,
                                    ws_tx.send(TungMessage::Binary(bytes.into())),
                                )
                                .await,
                                Ok(Ok(()))
                            ) {
                                return;
                            }
                        }
                        None => {
                            let _ = tokio::time::timeout(
                                WS_SEND_TIMEOUT,
                                ws_tx.send(TungMessage::Close(None)),
                            )
                            .await;
                            return;
                        }
                    },
                    _ = ping.tick() => {
                        if !matches!(
                            tokio::time::timeout(
                                WS_SEND_TIMEOUT,
                                ws_tx.send(TungMessage::Ping(Vec::new().into())),
                            )
                            .await,
                            Ok(Ok(()))
                        ) {
                            return;
                        }
                    }
                }
            }
        }));

        let discover_node = node.clone();
        let discover_conn = conn.clone();
        let _discover_task = AbortOnDrop(tokio::spawn(async move {
            let mut tick = tokio::time::interval(DISCOVER_INTERVAL);
            loop {
                tick.tick().await;
                if let Ok((_, peers)) = discover_node.member_peers().await
                    && !peers.is_empty()
                    && let Ok(reply) = discover_node.gateway_client.discover(&peers).await
                {
                    for online in reply.online {
                        discover_node.wake_sync(&online);
                    }
                }
                if discover_conn.tx.is_closed() {
                    return;
                }
            }
        }));

        let result: Result<()> = loop {
            match tokio::time::timeout(IDLE_TIMEOUT, ws_rx.next()).await {
                Err(_) => break Err(anyhow!("gateway connection idle timeout")),
                Ok(None) => break Ok(()),
                Ok(Some(Err(error))) => break Err(error.into()),
                Ok(Some(Ok(TungMessage::Close(_)))) => break Ok(()),
                Ok(Some(Ok(TungMessage::Ping(_) | TungMessage::Pong(_)))) => continue,
                Ok(Some(Ok(TungMessage::Binary(bytes)))) => {
                    if let Err(error) = handle_client_inbound(node, &conn, &bytes) {
                        tracing::debug!(event = "gateway.inbound_error", %error);
                    }
                }
                Ok(Some(Ok(TungMessage::Text(_) | TungMessage::Frame(_)))) => continue,
            }
        };

        drop(_discover_task);
        drop(_writer);
        conn.fail_all();
        *self.conn.write().expect("conn") = None;
        result
    }
}

/// How long to wait before attaching again. A restarted gateway drops its connections without
/// closing them, so whether an attach held decides, however it ended. One that ended sooner than
/// the longest wait keeps backing off, so two processes of one identity do not trade places fast.
fn reconnect_delay(previous: Option<Duration>, held: Option<Duration>) -> Duration {
    match previous {
        Some(previous) if held.is_none_or(|held| held < RECONNECT_MAX) => {
            (previous * 2).min(RECONNECT_MAX)
        }
        _ => RECONNECT_MIN,
    }
}

fn handle_client_inbound(node: &Arc<Runtime>, conn: &Arc<ClientConn>, bytes: &[u8]) -> Result<()> {
    let (kind, stream_id, payload) = decode_frame(bytes)?;
    match kind {
        KIND_OPEN_MCP => {
            if stream_id % 2 == 0 {
                bail!("gateway-initiated MCP stream must use odd stream_id");
            }
            if node.config.forwarding.any {
                let frame = encode_frame(
                    KIND_MCP_RESP,
                    stream_id,
                    &serde_json::to_vec(&json!({
                        "status": 403,
                        "message": "public gateway does not execute forwarded MCP requests"
                    }))?,
                )?;
                let _ = conn.tx.try_send(frame);
                return Ok(());
            }
            if payload.len() > MCP_FORWARD_MAX_FRAME {
                let frame = encode_frame(
                    KIND_MCP_RESP,
                    stream_id,
                    &serde_json::to_vec(&json!({
                        "status": 413,
                        "message": "forwarded MCP request too large"
                    }))?,
                )?;
                let _ = conn.tx.try_send(frame);
                return Ok(());
            }
            let Ok(permit) = node.mcp_forward_limits.open.clone().try_acquire_owned() else {
                let frame = encode_frame(
                    KIND_MCP_RESP,
                    stream_id,
                    &serde_json::to_vec(&json!({
                        "status": 503,
                        "message": "node MCP concurrency limit reached"
                    }))?,
                )?;
                let _ = conn.tx.try_send(frame);
                return Ok(());
            };
            let request: Value =
                serde_json::from_slice(payload).context("invalid forwarded MCP JSON")?;
            let node = node.clone();
            let tx = conn.tx.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let response = match tokio::time::timeout(
                    MCP_FORWARD_RPC_TIMEOUT,
                    crate::api::mcp::handle_forwarded_mcp_request(&node, request),
                )
                .await
                {
                    Ok(Ok(value)) => value,
                    Ok(Err(error)) => json!({
                        "status": 500,
                        "message": crate::logging::scrub(&error.to_string()),
                    }),
                    Err(_) => json!({
                        "status": 504,
                        "message": "forwarded MCP request timed out",
                    }),
                };
                if let Ok(bytes) = serde_json::to_vec(&response)
                    && let Ok(frame) = encode_frame(KIND_MCP_RESP, stream_id, &bytes)
                {
                    let _ = tx.send(frame).await;
                }
            });
        }
        KIND_OPEN_CLIENT => {
            if stream_id % 2 == 0 {
                let _ =
                    conn.tx
                        .try_send(encode_frame(KIND_CLOSE, stream_id, b"invalid_stream_id")?);
                return Ok(());
            }
            let (in_tx, in_rx) = mpsc::channel(STREAM_QUEUE_DEPTH);
            {
                let mut streams = conn.streams.lock().expect("streams");
                if streams.contains_key(&stream_id) {
                    let _ = conn.tx.try_send(encode_frame(
                        KIND_CLOSE,
                        stream_id,
                        b"duplicate_stream_id",
                    )?);
                    return Ok(());
                }
                if streams.len() >= MAX_STREAMS_PER_NODE {
                    let _ = conn
                        .tx
                        .try_send(encode_frame(KIND_CLOSE, stream_id, b"node_busy")?);
                    return Ok(());
                }
                streams.insert(stream_id, in_tx);
            }
            let weak_conn = Arc::downgrade(conn);
            let cleanup: StreamCleanup = Box::new(move || {
                if let Some(conn) = weak_conn.upgrade() {
                    conn.streams.lock().expect("streams").remove(&stream_id);
                }
            });
            let stream = GatewayClientStream {
                stream_id,
                tx: conn.tx.clone(),
                rx: in_rx,
                cleanup: Some(cleanup),
                closed: false,
            };
            let node = node.clone();
            let guard = ClientStreamGuard {
                conn: conn.clone(),
                stream_id,
                source_id: None,
            };
            tokio::spawn(async move {
                let _guard = guard;
                if let Err(error) = crate::client::serve_gateway_socket(node, stream).await {
                    tracing::debug!(event = "gateway.client_closed", %error);
                }
            });
        }
        KIND_OPEN_PEER => {
            if stream_id % 2 == 0 {
                let _ =
                    conn.tx
                        .try_send(encode_frame(KIND_CLOSE, stream_id, b"invalid_stream_id")?);
                return Ok(());
            }
            let (source_id, alpn) = match decode_open_peer(payload) {
                Ok(parsed) => parsed,
                Err(_) => {
                    let _ = conn.tx.try_send(encode_frame(
                        KIND_CLOSE,
                        stream_id,
                        b"invalid_open_peer",
                    )?);
                    return Ok(());
                }
            };
            if node.identity.device_id().ok().as_deref() == Some(source_id.as_str()) {
                let _ = conn
                    .tx
                    .try_send(encode_frame(KIND_CLOSE, stream_id, b"self_source")?);
                return Ok(());
            }
            let (in_tx, in_rx) = mpsc::channel(STREAM_QUEUE_DEPTH);
            {
                let mut streams = conn.streams.lock().expect("streams");
                if streams.contains_key(&stream_id) {
                    let _ = conn.tx.try_send(encode_frame(
                        KIND_CLOSE,
                        stream_id,
                        b"duplicate_stream_id",
                    )?);
                    return Ok(());
                }
                if streams.len() >= MAX_STREAMS_PER_NODE {
                    let _ = conn
                        .tx
                        .try_send(encode_frame(KIND_CLOSE, stream_id, b"node_busy")?);
                    return Ok(());
                }
                if alpn == net::JOIN {
                    let mut joins = conn.inbound_joins.lock().expect("inbound_joins");
                    if joins.len() >= join::MAX_INBOUND_JOIN_STREAMS
                        || joins.values().filter(|id| **id == source_id).count()
                            >= join::MAX_INBOUND_JOIN_STREAMS_PER_SOURCE
                    {
                        let _ =
                            conn.tx
                                .try_send(encode_frame(KIND_CLOSE, stream_id, b"join_busy")?);
                        return Ok(());
                    }
                    joins.insert(stream_id, source_id.clone());
                }
                let mut counts = conn
                    .inbound_peer_counts
                    .lock()
                    .expect("inbound_peer_counts");
                let count = counts.entry(source_id.clone()).or_default();
                if *count >= MAX_INBOUND_PEER_STREAMS_PER_SOURCE {
                    conn.inbound_joins
                        .lock()
                        .expect("inbound_joins")
                        .remove(&stream_id);
                    let _ = conn
                        .tx
                        .try_send(encode_frame(KIND_CLOSE, stream_id, b"source_busy")?);
                    return Ok(());
                }
                *count += 1;
                streams.insert(stream_id, in_tx);
            }
            let node = node.clone();
            let conn = conn.clone();
            let guard = ClientStreamGuard {
                conn: conn.clone(),
                stream_id,
                source_id: Some(source_id.clone()),
            };
            tokio::spawn(async move {
                let _guard = guard;
                let res =
                    serve_inbound_peer(&node, &conn.tx, stream_id, &source_id, alpn, in_rx).await;
                if let Err(error) = res {
                    tracing::debug!(event = "gateway.peer_error", peer = %source_id, %error);
                }
            });
        }
        KIND_DATA => {
            let tx = conn
                .streams
                .lock()
                .expect("streams")
                .get(&stream_id)
                .cloned();
            let oversized = payload.len() > join::MAX_JOIN_REQUEST_BYTES
                && conn
                    .inbound_joins
                    .lock()
                    .expect("inbound_joins")
                    .contains_key(&stream_id);
            if let Some(tx) = tx
                && (oversized || tx.try_send(Some(payload.to_vec())).is_err())
            {
                conn.streams.lock().expect("streams").remove(&stream_id);
                let _ = tx.try_send(None);
                if let Ok(close) = encode_frame(KIND_CLOSE, stream_id, b"backpressure") {
                    let _ = conn.tx.try_send(close);
                }
            }
        }
        KIND_CLOSE => {
            if let Some(tx) = conn.streams.lock().expect("streams").remove(&stream_id) {
                let _ = tx.try_send(None);
            }
        }
        KIND_DISCOVER_RESP => {
            if let Some(waiter) = conn
                .pending_discover
                .lock()
                .expect("pending_discover")
                .remove(&stream_id)
            {
                let reply = serde_json::from_slice::<DiscoverReply>(payload)
                    .context("invalid discover response");
                let _ = waiter.send(reply);
            }
        }
        _ => bail!("unknown inbound gateway frame kind {kind}"),
    }
    Ok(())
}

async fn serve_inbound_peer(
    node: &Arc<Runtime>,
    out_tx: &mpsc::Sender<Vec<u8>>,
    stream_id: u32,
    source_id: &str,
    alpn: &'static [u8],
    in_rx: mpsc::Receiver<Option<Vec<u8>>>,
) -> Result<()> {
    let answer = answer_inbound_peer(node, out_tx, stream_id, source_id, alpn, in_rx);
    if alpn == net::JOIN {
        return tokio::time::timeout(join::JOIN_STREAM_LIFETIME, answer)
            .await
            .context("inbound gateway join timed out")?;
    }
    answer.await
}

async fn answer_inbound_peer(
    node: &Arc<Runtime>,
    out_tx: &mpsc::Sender<Vec<u8>>,
    stream_id: u32,
    source_id: &str,
    alpn: &'static [u8],
    mut in_rx: mpsc::Receiver<Option<Vec<u8>>>,
) -> Result<()> {
    let prologue = peer_noise_prologue(alpn);
    let mut channel = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
        let mut hs: Handshake = node
            .identity
            .handshake(false, Some(source_id.to_owned()), &prologue)
            .map_err(|e| anyhow!("{e}"))?;
        let m1 = recv_stream_bytes(&mut in_rx, "peer closed before handshake").await?;
        let _ = hs.read(&m1).map_err(|e| anyhow!("{e}"))?;
        let m2 = hs.write(&[]).map_err(|e| anyhow!("{e}"))?;
        out_tx
            .send(encode_frame(KIND_DATA, stream_id, &m2)?)
            .await
            .map_err(|_| anyhow!("gateway disconnected"))?;
        let m3 = recv_stream_bytes(&mut in_rx, "peer closed during handshake").await?;
        let _ = hs.read(&m3).map_err(|e| anyhow!("{e}"))?;
        hs.finish().map_err(|e| anyhow!("{e}"))
    })
    .await
    .context("inbound gateway peer handshake timed out")??;

    tokio::time::timeout(INBOUND_PEER_TIMEOUT, async {
        let joining = alpn == net::JOIN;
        let req_bytes = if joining {
            read_join_request(&mut channel, &mut in_rx).await?
        } else {
            read_noise_message(&mut channel, &mut in_rx).await?
        };
        let request: Value =
            serde_json::from_slice(&req_bytes).context("invalid peer JSON request")?;
        let answer = if joining {
            crate::client::answer_join(node, source_id, request).await
        } else {
            node.handle_gateway_peer_request(alpn, source_id, &request)
                .await
        };
        let envelope = match answer {
            Ok(result) => json!({ "result": result }),
            Err(error) => net::peer_failure(error),
        };
        let mut resp_bytes = serde_json::to_vec(&envelope)?;
        // Leave room for the handshake and record overhead inside the gateway's budget.
        if joining && resp_bytes.len() > join::MAX_JOIN_REPLY_BYTES - 64 * 1024 {
            resp_bytes = serde_json::to_vec(&net::peer_failure(anyhow!(
                "join reply too large for the gateway"
            )))?;
        }
        for rec in channel
            .seal_message(&resp_bytes)
            .map_err(|e| anyhow!("{e}"))?
        {
            out_tx
                .send(encode_frame(KIND_DATA, stream_id, &rec)?)
                .await
                .map_err(|_| anyhow!("gateway disconnected"))?;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("inbound gateway peer request timed out")?
}

async fn recv_stream_bytes(rx: &mut mpsc::Receiver<Option<Vec<u8>>>, eof: &str) -> Result<Vec<u8>> {
    match rx.recv().await {
        Some(Some(bytes)) => Ok(bytes),
        Some(None) | None => bail!("{eof}"),
    }
}

async fn read_noise_message(
    channel: &mut Channel,
    rx: &mut mpsc::Receiver<Option<Vec<u8>>>,
) -> Result<Vec<u8>> {
    loop {
        let rec = recv_stream_bytes(rx, "peer closed before message completed").await?;
        if let Some(plaintext) = channel.open_record(&rec).map_err(|e| anyhow!("{e}"))? {
            return Ok(plaintext);
        }
    }
}

/// A join request fits one record, so a stranger cannot make this Node buffer more.
async fn read_join_request(
    channel: &mut Channel,
    rx: &mut mpsc::Receiver<Option<Vec<u8>>>,
) -> Result<Vec<u8>> {
    let rec = recv_stream_bytes(rx, "peer closed before message completed").await?;
    ensure!(
        rec.len() <= join::MAX_JOIN_REQUEST_BYTES,
        "join request too large"
    );
    channel
        .open_record(&rec)
        .map_err(|e| anyhow!("{e}"))?
        .context("join request too large")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        api::{Site, browser_router},
        config::{self, Config},
        crypto::LocalIdentity,
    };
    use std::net::SocketAddr;
    use tokio::net::TcpListener;

    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn spawn_test_node(
        label: &str,
        forwarding_any: bool,
        gateway_url: Option<String>,
    ) -> Result<(
        Arc<Runtime>,
        TempDir,
        Option<(String, tokio::task::JoinHandle<()>)>,
    )> {
        let dir = TempDir(std::env::temp_dir().join(format!(
            "vibeface-gw-test-{label}-{}",
            uuid::Uuid::new_v4().simple()
        )));
        config::private_dir(&dir.0)?;
        let identity = LocalIdentity::generate();
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let origin = format!("http://{addr}");
        let mut cfg = Config::local(addr, vec![], true);
        cfg.local_listen = SocketAddr::from(([127, 0, 0, 1], 0));
        cfg.public_url = origin.clone();
        cfg.web_enabled = true;
        cfg.forwarding.any = forwarding_any;
        cfg.network.mesh.enabled = false;
        cfg.network.mesh.allow_private = true;
        cfg.network.gateway = gateway_url;
        config::private_write(
            &dir.0.join("data-epoch.json"),
            &serde_json::to_vec(&json!({"data_epoch": config::DATA_EPOCH}))?,
        )?;
        config::private_write(
            &dir.0.join("identity.json"),
            &serde_json::to_vec(&identity)?,
        )?;
        cfg.save(&dir.0)?;
        let node = Arc::new(Runtime::open(&dir.0).await?);
        if forwarding_any {
            let site = Site::parse(&origin)?;
            let app = browser_router(node.clone(), vec![site], false);
            let server = tokio::spawn(async move {
                let _ = axum::serve(
                    listener,
                    app.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .await;
            });
            Ok((node, dir, Some((origin, server))))
        } else {
            drop(listener);
            Ok((node, dir, None))
        }
    }

    async fn install_pair_network(a: &Arc<Runtime>, b: &Arc<Runtime>) -> Result<String> {
        let root = LocalIdentity::generate();
        let fixture =
            root.sign_network_fixture(1, vec![a.identity.device_id()?, b.identity.device_id()?])?;
        let network_id = fixture.genesis.network_id.clone();
        a.install_membership(fixture.clone()).await?;
        b.install_membership(fixture).await?;
        Ok(network_id)
    }

    async fn wait_attached(gw: &Arc<Runtime>, nodes: &[(&Arc<Runtime>, &str)]) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let all_up = nodes
                .iter()
                .all(|(n, id)| gw.gateway_hub.is_attached(id) && n.gateway_client.is_connected());
            if all_up {
                return Ok(());
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "nodes did not attach in time"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[test]
    fn frame_and_open_peer_codec_enforce_bounds_and_alpns() -> Result<()> {
        let encoded = encode_frame(KIND_DATA, 42, b"hello")?;
        let (kind, stream_id, payload) = decode_frame(&encoded)?;
        assert_eq!(kind, KIND_DATA);
        assert_eq!(stream_id, 42);
        assert_eq!(payload, b"hello");
        assert!(decode_frame(&[1, 2, 3]).is_err());

        let id = LocalIdentity::generate().device_id()?;
        let sync_open = encode_open_peer(&id, net::SYNC)?;
        assert_eq!(decode_open_peer(&sync_open)?, (id.clone(), net::SYNC));
        let rpc_open = encode_open_peer(&id, net::RPC)?;
        assert_eq!(decode_open_peer(&rpc_open)?, (id.clone(), net::RPC));

        let join_open = encode_open_peer(&id, net::JOIN)?;
        assert_eq!(decode_open_peer(&join_open)?, (id.clone(), net::JOIN));

        let bad_alpn = encode_open_peer(&id, net::MCP)?;
        assert!(decode_open_peer(&bad_alpn).is_err());
        Ok(())
    }

    #[test]
    fn effective_gateway_normalizes_case_and_trailing_slash() -> Result<()> {
        let mut cfg = net::NetworkConfig::default();
        assert_eq!(cfg.effective_gateway(false), None);

        cfg.mesh.enabled = true;
        cfg.mesh.network = net::mesh::DEFAULT_NETWORK.to_owned();
        assert!(cfg.effective_gateway(false).is_some());
        assert_eq!(cfg.effective_gateway(true), None);

        cfg.gateway = Some(String::new());
        assert_eq!(cfg.effective_gateway(false), None);

        cfg.gateway = Some("HTTPS://GW.Example.com:8443/".to_owned());
        assert_eq!(
            cfg.effective_gateway(false).as_deref(),
            Some("https://gw.example.com:8443")
        );
        assert_eq!(
            build_ws_url("HTTPS://GW.Example.com:8443/")?,
            "wss://gw.example.com:8443/api/gateway/attach"
        );
        Ok(())
    }

    #[tokio::test]
    async fn gateway_attach_rejects_non_public_and_bad_signatures_and_overflow_ts() -> Result<()> {
        let (priv_node, _priv_dir, _) = spawn_test_node("priv", false, None).await?;
        let priv_listener = TcpListener::bind("127.0.0.1:0").await?;
        let priv_addr = priv_listener.local_addr()?;
        let priv_app = browser_router(
            priv_node.clone(),
            vec![Site::parse(&format!("http://{priv_addr}"))?],
            false,
        );
        let priv_handle = tokio::spawn(async move {
            let _ = axum::serve(
                priv_listener,
                priv_app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        let err = tokio_tungstenite::connect_async(format!("ws://{priv_addr}/api/gateway/attach"))
            .await
            .expect_err("non-public node must refuse attach");
        assert!(err.to_string().contains("403"), "{err}");
        priv_handle.abort();

        let (gw, _gw_dir, Some((gw_origin, gw_handle))) =
            spawn_test_node("gw-auth", true, None).await?
        else {
            unreachable!()
        };
        let ws_url = build_ws_url(&gw_origin)?;
        for ts_ms in [now_ms(), i64::MIN] {
            let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await?;
            let Some(Ok(TungMessage::Text(challenge_text))) = ws.next().await else {
                bail!("missing challenge");
            };
            let _challenge: ChallengeMsg = serde_json::from_str(&challenge_text)?;
            let rogue = LocalIdentity::generate();
            let bad_reg = json!({
                "type": "register",
                "device_id": rogue.device_id()?,
                "ts_ms": ts_ms,
                "sig": "00".repeat(64),
            });
            ws.send(TungMessage::Text(bad_reg.to_string().into()))
                .await?;
            let closed = ws.next().await;
            assert!(
                matches!(
                    closed,
                    None | Some(Ok(TungMessage::Close(_))) | Some(Err(_))
                ),
                "bad attach must close socket: {closed:?}"
            );
        }
        assert_eq!(gw.gateway_hub.attached_count(), 0);
        gw_handle.abort();
        Ok(())
    }

    #[tokio::test]
    async fn a_session_forwarded_over_the_attach_reports_the_gateway_path() -> Result<()> {
        let (gw, _gw_dir, Some((gw_origin, gw_handle))) =
            spawn_test_node("gw-path", true, None).await?
        else {
            unreachable!()
        };
        let (node, _dir, _) = spawn_test_node("node-path", false, Some(gw_origin.clone())).await?;
        let id = node.identity.device_id()?;
        let root = LocalIdentity::generate();
        node.install_membership(root.sign_network_fixture(1, vec![id.clone()])?)
            .await?;
        let task = tokio::spawn(
            node.gateway_client
                .clone()
                .run_loop(node.clone(), gw_origin.clone()),
        );
        wait_attached(&gw, &[(&node, &id)]).await?;

        let admin =
            vibeface_secure::Identity::from_secret_hex(&root.fixture_admin().secret_key_hex)
                .map_err(|e| anyhow!("{e}"))?;
        let client = vibeface_client::Client::new(
            vibeface_client::Connection::open(&gw_origin, &admin, &id).await?,
        );
        client.raw_call("authenticate", json!({})).await?;
        let nodes = client.rpc("nodes", json!({})).await?;
        assert_eq!(nodes["session_path"]["kind"], "gateway");

        task.abort();
        gw_handle.abort();
        Ok(())
    }

    #[tokio::test]
    async fn gateway_attach_forwards_mcp_client_discover_and_concurrent_e2e_sync() -> Result<()> {
        let (gw, gw_dir, Some((gw_origin, gw_handle))) =
            spawn_test_node("gw-full", true, None).await?
        else {
            unreachable!()
        };
        let (node_a, _dir_a, _) = spawn_test_node("node-a", false, Some(gw_origin.clone())).await?;
        let (node_b, _dir_b, _) = spawn_test_node("node-b", false, Some(gw_origin.clone())).await?;
        let id_a = node_a.identity.device_id()?;
        let id_b = node_b.identity.device_id()?;
        let network_id = install_pair_network(&node_a, &node_b).await?;

        let ca = node_a.gateway_client.clone();
        let na = node_a.clone();
        let go_a = gw_origin.clone();
        let task_a = tokio::spawn(async move { ca.run_loop(na, go_a).await });

        let cb = node_b.gateway_client.clone();
        let nb = node_b.clone();
        let go_b = gw_origin.clone();
        let task_b = tokio::spawn(async move { cb.run_loop(nb, go_b).await });

        wait_attached(&gw, &[(&node_a, &id_a), (&node_b, &id_b)]).await?;
        // Clear the initial discover_task tick's DISCOVER_MIN_GAP window.
        tokio::time::sleep(DISCOVER_MIN_GAP + Duration::from_millis(100)).await;

        // 1. Discovery finds peer B online.
        let discovered = node_a
            .gateway_client
            .discover(&[id_b.clone(), "00".repeat(32)])
            .await?;
        assert_eq!(discovered.online, vec![id_b.clone()]);

        // 2. Concurrent bidirectional E2E-encrypted Noise SYNC (tests AB/BA deadlock freedom).
        let hello = json!({"type": "hello", "network_id": network_id, "vector": {}});
        let ((res_ab, sent_ab), (res_ba, sent_ba)) = tokio::join!(
            node_a.gateway_client.peer_request(
                &node_a.identity,
                &id_b,
                net::SYNC,
                &hello,
                Duration::from_secs(5),
            ),
            node_b.gateway_client.peer_request(
                &node_b.identity,
                &id_a,
                net::SYNC,
                &hello,
                Duration::from_secs(5),
            ),
        );
        assert!(sent_ab && sent_ba);
        assert_eq!(res_ab?["network_id"].as_str(), Some(network_id.as_str()));
        assert_eq!(res_ba?["network_id"].as_str(), Some(network_id.as_str()));

        // 3. Relayed /api/client WebSocket cleans up both hub and client stream maps on close.
        let mut client_stream = gw.gateway_hub.open_client(&id_a).await?;
        assert_eq!(gw.gateway_hub.peer_stream_count(&id_a), 1);
        client_stream.send(AxumMessage::Close(None)).await?;
        drop(client_stream);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(gw.gateway_hub.peer_stream_count(&id_a), 0);
        assert_eq!(node_a.gateway_client.stream_count(), 0);
        assert_eq!(node_b.gateway_client.stream_count(), 0);

        // 4. Outer cancellation of peer_request cleans up stream maps immediately via RAII guard.
        let slow_cancel = tokio::time::timeout(
            Duration::from_nanos(1),
            node_a.gateway_client.peer_request(
                &node_a.identity,
                &id_b,
                net::SYNC,
                &hello,
                Duration::from_secs(5),
            ),
        )
        .await;
        assert!(slow_cancel.is_err());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(node_a.gateway_client.stream_count(), 0);
        assert_eq!(gw.gateway_hub.peer_stream_count(&id_a), 0);

        // 5. MCP forwarding over the outbound attach WebSocket (no iroh needed).
        let minted = node_a.create_mcp_token("gw-test").await?;
        let token = minted["token"]
            .as_str()
            .context("missing token")?
            .to_owned();
        let http = reqwest::Client::new();
        let mcp_res = http
            .post(format!("{gw_origin}/mcp"))
            .bearer_auth(&token)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": {"name": "gw-test", "version": "1.0"}
                }
            }))
            .send()
            .await?;
        assert_eq!(mcp_res.status(), reqwest::StatusCode::OK);
        let mcp_body: Value = mcp_res.json().await?;
        assert_eq!(mcp_body["result"]["serverInfo"]["name"], "vibeface");

        // 6. Gateway keeps zero MCP/user state files on disk.
        let entries: Vec<String> = std::fs::read_dir(&gw_dir.0)?
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !entries.iter().any(|name| name.starts_with("mcp-")),
            "gateway persisted MCP state: {entries:?}"
        );

        task_a.abort();
        task_b.abort();
        gw_handle.abort();
        Ok(())
    }

    #[test]
    fn reconnect_starts_over_after_an_attach_that_held() {
        let mut delay = reconnect_delay(None, None);
        assert_eq!(delay, RECONNECT_MIN);
        for _ in 0..10 {
            delay = reconnect_delay(Some(delay), None);
        }
        assert_eq!(delay, RECONNECT_MAX);
        // Every later restart of the gateway is retried as soon as the first.
        for _ in 0..5 {
            delay = reconnect_delay(Some(delay), Some(RECONNECT_MAX));
            assert_eq!(delay, RECONNECT_MIN);
            delay = reconnect_delay(Some(delay), None);
            assert_eq!(delay, RECONNECT_MIN * 2);
        }
        assert_eq!(
            reconnect_delay(Some(RECONNECT_MIN), Some(Duration::ZERO)),
            RECONNECT_MIN * 2
        );
    }

    #[tokio::test]
    async fn an_attach_counts_even_when_the_gateway_drops_it() -> Result<()> {
        let (node, _dir, _) = spawn_test_node("node-drop", false, None).await?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = build_ws_url(&format!("http://{}", listener.local_addr()?))?;
        let gateway_id = LocalIdentity::generate().device_id()?;
        let device_id = node.identity.device_id()?;
        let client = node.gateway_client.clone();
        let server = tokio::spawn(async move {
            drop(listener.accept().await?);
            let (socket, _) = listener.accept().await?;
            let mut ws = tokio_tungstenite::accept_async(socket).await?;
            let challenge = json!({"type":"challenge","gateway_id":gateway_id,"nonce":"n"});
            ws.send(TungMessage::Text(challenge.to_string().into()))
                .await?;
            ws.next().await.context("no registration")??;
            let ack = json!({"type":"registered","device_id":device_id});
            ws.send(TungMessage::Text(ack.to_string().into())).await?;
            ensure!(client.wait_connected(Duration::from_secs(5)).await);
            anyhow::Ok(())
        });
        let mut attached = None;
        assert!(
            node.gateway_client
                .run_once(&node, &url, &mut attached)
                .await
                .is_err()
        );
        assert!(attached.is_none());
        assert!(
            node.gateway_client
                .run_once(&node, &url, &mut attached)
                .await
                .is_err()
        );
        assert!(attached.is_some());
        server.await?
    }

    #[tokio::test]
    async fn gateway_rejects_invalid_stream_id_parity() -> Result<()> {
        let (gw, _gw_dir, Some((gw_origin, gw_handle))) =
            spawn_test_node("gw-parity", true, None).await?
        else {
            unreachable!()
        };
        let ws_url = build_ws_url(&gw_origin)?;
        let id = LocalIdentity::generate();
        let target = LocalIdentity::generate().device_id()?;
        let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await?;
        let Some(Ok(TungMessage::Text(ch_text))) = ws.next().await else {
            bail!("missing challenge");
        };
        let ch: ChallengeMsg = serde_json::from_str(&ch_text)?;
        let ts_ms = now_ms();
        let sec = vibeface_secure::Identity::from_secret_hex(&id.secret_key_hex)
            .map_err(|e| anyhow!("{e}"))?;
        let reg = RegisterMsg {
            kind: "register".into(),
            device_id: id.device_id()?,
            ts_ms,
            sig: sec.sign_message(&attach_signing_bytes(&ch.gateway_id, &ch.nonce, ts_ms)),
        };
        ws.send(TungMessage::Text(serde_json::to_string(&reg)?.into()))
            .await?;
        let Some(Ok(TungMessage::Text(ack))) = ws.next().await else {
            bail!("missing ack");
        };
        assert!(ack.contains("registered"));

        // Send odd stream_id (reserved for gateway) as client OPEN_PEER.
        let bad = encode_frame(KIND_OPEN_PEER, 1, &encode_open_peer(&target, net::SYNC)?)?;
        ws.send(TungMessage::Binary(bad.into())).await?;
        let Some(Ok(TungMessage::Binary(resp))) = ws.next().await else {
            bail!("expected KIND_CLOSE reply");
        };
        let (kind, sid, reason) = decode_frame(&resp)?;
        assert_eq!(kind, KIND_CLOSE);
        assert_eq!(sid, 1);
        assert_eq!(reason, b"invalid_stream_id");
        assert_eq!(gw.gateway_hub.peer_stream_count(&id.device_id()?), 0);
        gw_handle.abort();
        Ok(())
    }
}
