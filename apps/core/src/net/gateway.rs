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
//!
//! - MCP/OAuth requests travel as `OPEN_MCP` / `MCP_RESP` JSON payloads.
//! - `/api/client` sessions travel as `OPEN_CLIENT` + `DATA` / `CLOSE` (Noise E2E ends at the
//!   target Node).
//! - Node-to-Node `SYNC`/`RPC` requests travel as `OPEN_PEER` + `DATA` / `CLOSE` wrapped in
//!   `vibeface_secure` Noise XX (`Noise_XX_25519_ChaChaPoly_SHA256`), so the gateway only relays
//!   ciphertext.

use crate::{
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
        Arc, Mutex, RwLock,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message as TungMessage;
use vibeface_protocol::client_frame::{FrameKind, HEADER_BYTES, decode_header, encode_header};
use vibeface_secure::{Channel, Handshake};

const ATTACH_DOMAIN: &[u8] = b"vibeface:gateway-attach:v1";
const PEER_NOISE_PROLOGUE_PREFIX: &[u8] = b"vibeface:gateway-peer:v1:";

pub const MAX_ATTACHED_NODES: usize = 4096;
pub const MAX_ATTACH_PER_IP: usize = 64;
pub const MAX_STREAMS_PER_NODE: usize = 64;
pub const MAX_GATEWAY_STREAMS: usize = 2048;
pub const MAX_DISCOVER_IDS: usize = 64;
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024 + 4096;
const MAX_HANDSHAKE_BYTES: usize = 16 * 1024;
const STREAM_QUEUE_DEPTH: usize = 64;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(25);
const IDLE_TIMEOUT: Duration = Duration::from_secs(75);
const DISCOVER_INTERVAL: Duration = Duration::from_secs(60);
const CLOCK_SKEW_MS: i64 = 300_000;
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

/// Bidirectional stream adapter used by `client::ClientSocket::Gateway`.
pub struct GatewayClientStream {
    stream_id: u32,
    tx: mpsc::Sender<Vec<u8>>,
    rx: mpsc::Receiver<Option<Vec<u8>>>,
    closed: bool,
}

impl GatewayClientStream {
    pub(crate) async fn next(&mut self) -> Option<Result<AxumMessage>> {
        if self.closed {
            return None;
        }
        match self.rx.recv().await {
            Some(Some(bytes)) => Some(decode_client_ws_message(&bytes)),
            Some(None) | None => {
                self.closed = true;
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
                self.closed = true;
                let frame = encode_frame(KIND_CLOSE, self.stream_id, b"")?;
                let _ = self.tx.send(frame).await;
                Ok(())
            }
        }
    }
}

impl Drop for GatewayClientStream {
    fn drop(&mut self) {
        if !self.closed {
            if let Ok(frame) = encode_frame(KIND_CLOSE, self.stream_id, b"") {
                let _ = self.tx.try_send(frame);
            }
        }
    }
}

enum HubRoute {
    LocalClient(mpsc::Sender<Option<Vec<u8>>>),
    Peer {
        peer_tx: mpsc::Sender<Vec<u8>>,
        peer_stream_id: u32,
        peer_id: String,
        #[allow(dead_code)]
        permit: tokio::sync::OwnedSemaphorePermit,
    },
}

struct AttachedPeer {
    conn_id: u64,
    tx: mpsc::Sender<Vec<u8>>,
    next_stream_id: AtomicU32,
    pending_mcp: Mutex<HashMap<u32, oneshot::Sender<Result<Value>>>>,
    streams: Mutex<HashMap<u32, HubRoute>>,
    shutdown: Mutex<Option<oneshot::Sender<()>>>,
}

impl AttachedPeer {
    fn new(conn_id: u64, tx: mpsc::Sender<Vec<u8>>, shutdown: oneshot::Sender<()>) -> Self {
        Self {
            conn_id,
            tx,
            // Gateway-allocated stream IDs are odd (1, 3, 5, ...).
            next_stream_id: AtomicU32::new(1),
            pending_mcp: Mutex::new(HashMap::new()),
            streams: Mutex::new(HashMap::new()),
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
                HubRoute::LocalClient(tx) => {
                    let _ = tx.try_send(None);
                }
                HubRoute::Peer {
                    peer_tx,
                    peer_stream_id,
                    ..
                } => {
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
}

impl Default for GatewayHub {
    fn default() -> Self {
        Self {
            attached: RwLock::new(HashMap::new()),
            per_ip: Mutex::new(HashMap::new()),
            next_conn_id: AtomicU64::new(1),
            active_streams: Arc::new(Semaphore::new(MAX_GATEWAY_STREAMS)),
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
        let mut attached = self.hub.attached.write().expect("attached");
        if attached
            .get(&self.device_id)
            .is_some_and(|peer| peer.conn_id == self.conn_id)
        {
            if let Some(removed) = attached.remove(&self.device_id) {
                removed.fail_all();
            }
        }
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
        if peer.tx.send(frame).await.is_err() {
            peer.pending_mcp
                .lock()
                .expect("pending_mcp")
                .remove(&stream_id);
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
        peer.pending_mcp
            .lock()
            .expect("pending_mcp")
            .remove(&stream_id);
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
        let stream_id = peer.alloc_stream_id();
        let (in_tx, in_rx) = mpsc::channel(STREAM_QUEUE_DEPTH);
        {
            let mut streams = peer.streams.lock().expect("streams");
            ensure!(
                streams.len() < MAX_STREAMS_PER_NODE,
                "target node has too many relayed streams"
            );
            streams.insert(stream_id, HubRoute::LocalClient(in_tx));
        }
        let frame = encode_frame(KIND_OPEN_CLIENT, stream_id, b"")?;
        if peer.tx.send(frame).await.is_err() {
            peer.streams.lock().expect("streams").remove(&stream_id);
            bail!("attached node disconnected");
        }
        Ok(GatewayClientStream {
            stream_id,
            tx: peer.tx.clone(),
            rx: in_rx,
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
        let skew = (now_ms() - reg.ts_ms).abs();
        ensure!(
            skew <= CLOCK_SKEW_MS,
            "attach timestamp outside allowed clock skew"
        );
        let msg = attach_signing_bytes(&gateway_id, &nonce, reg.ts_ms);
        vibeface_secure::verify_message(&reg.device_id, &msg, &reg.sig)
            .map_err(|e| anyhow!("{e}"))?;

        let device_id = reg.device_id;
        let conn_id = self.next_conn_id.fetch_add(1, Ordering::Relaxed);
        let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(128);
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel();
        let peer = Arc::new(AttachedPeer::new(conn_id, out_tx, shutdown_tx));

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

        let writer = tokio::spawn(async move {
            let mut ping = tokio::time::interval(KEEPALIVE_INTERVAL);
            ping.tick().await;
            loop {
                tokio::select! {
                    biased;
                    frame = out_rx.recv() => match frame {
                        Some(bytes) => {
                            if ws_tx.send(AxumMessage::Binary(bytes.into())).await.is_err() {
                                return;
                            }
                        }
                        None => {
                            let _ = ws_tx.send(AxumMessage::Close(None)).await;
                            return;
                        }
                    },
                    _ = ping.tick() => {
                        if ws_tx.send(AxumMessage::Ping(Vec::new().into())).await.is_err() {
                            return;
                        }
                    }
                }
            }
        });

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

        writer.abort();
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
                let route = {
                    let streams = source.streams.lock().expect("streams");
                    match streams.get(&stream_id) {
                        Some(HubRoute::LocalClient(tx)) => Some((Some(tx.clone()), None)),
                        Some(HubRoute::Peer {
                            peer_tx,
                            peer_stream_id,
                            ..
                        }) => Some((None, Some((peer_tx.clone(), *peer_stream_id)))),
                        None => None,
                    }
                };
                if let Some((Some(tx), _)) = route {
                    if tx.try_send(Some(payload.to_vec())).is_err() {
                        source.streams.lock().expect("streams").remove(&stream_id);
                        let _ = tx.try_send(None);
                    }
                } else if let Some((_, Some((peer_tx, peer_stream_id)))) = route {
                    if let Ok(frame) = encode_frame(KIND_DATA, peer_stream_id, payload) {
                        let _ = peer_tx.try_send(frame);
                    }
                }
            }
            KIND_CLOSE => {
                let removed = source.streams.lock().expect("streams").remove(&stream_id);
                if let Some(route) = removed {
                    match route {
                        HubRoute::LocalClient(tx) => {
                            let _ = tx.try_send(None);
                        }
                        HubRoute::Peer {
                            peer_tx,
                            peer_stream_id,
                            peer_id,
                            ..
                        } => {
                            if let Some(other) = self
                                .attached
                                .read()
                                .expect("attached")
                                .get(&peer_id)
                                .cloned()
                            {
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
                let target_stream_id = target.alloc_stream_id();
                {
                    let mut src_streams = source.streams.lock().expect("streams");
                    let mut dst_streams = target.streams.lock().expect("streams");
                    if src_streams.len() >= MAX_STREAMS_PER_NODE
                        || dst_streams.len() >= MAX_STREAMS_PER_NODE
                    {
                        drop(dst_streams);
                        drop(src_streams);
                        let _ = source.tx.try_send(encode_frame(
                            KIND_CLOSE,
                            stream_id,
                            b"stream_limit",
                        )?);
                        return Ok(());
                    }
                    src_streams.insert(
                        stream_id,
                        HubRoute::Peer {
                            peer_tx: target.tx.clone(),
                            peer_stream_id: target_stream_id,
                            peer_id: target_id.clone(),
                            permit: permit_a,
                        },
                    );
                    dst_streams.insert(
                        target_stream_id,
                        HubRoute::Peer {
                            peer_tx: source.tx.clone(),
                            peer_stream_id: stream_id,
                            peer_id: source_id.to_owned(),
                            permit: permit_b,
                        },
                    );
                }
                let open_payload = encode_open_peer(source_id, alpn)?;
                let open_frame = encode_frame(KIND_OPEN_PEER, target_stream_id, &open_payload)?;
                if target.tx.try_send(open_frame).is_err() {
                    source.streams.lock().expect("streams").remove(&stream_id);
                    target
                        .streams
                        .lock()
                        .expect("streams")
                        .remove(&target_stream_id);
                    let _ =
                        source
                            .tx
                            .try_send(encode_frame(KIND_CLOSE, stream_id, b"target_offline")?);
                }
            }
            KIND_DISCOVER_REQ => {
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

struct ClientConn {
    tx: mpsc::Sender<Vec<u8>>,
    next_stream_id: AtomicU32,
    pending_discover: Mutex<HashMap<u32, oneshot::Sender<Result<DiscoverReply>>>>,
    streams: Mutex<HashMap<u32, mpsc::Sender<Option<Vec<u8>>>>>,
}

impl ClientConn {
    fn new(tx: mpsc::Sender<Vec<u8>>) -> Self {
        Self {
            tx,
            // Client-allocated stream IDs are even (2, 4, 6, ...).
            next_stream_id: AtomicU32::new(2),
            pending_discover: Mutex::new(HashMap::new()),
            streams: Mutex::new(HashMap::new()),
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
        if conn.tx.send(frame).await.is_err() {
            conn.pending_discover
                .lock()
                .expect("pending_discover")
                .remove(&stream_id);
            bail!("gateway disconnected");
        }
        let result = tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .context("gateway discover timed out")?
            .context("gateway disconnected")?;
        conn.pending_discover
            .lock()
            .expect("pending_discover")
            .remove(&stream_id);
        result
    }

    /// Sends one end-to-end encrypted (`Noise_XX`) `SYNC` or `RPC` request through the gateway.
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
            let response_bytes = read_noise_message(&mut channel, &mut in_rx).await?;
            let reply: Value = serde_json::from_slice(&response_bytes)
                .context("invalid peer JSON response over gateway")?;
            if let Some(error) = reply["error"].as_str() {
                bail!("{error}");
            }
            Ok(reply["result"].clone())
        })
        .await;

        conn.streams.lock().expect("streams").remove(&stream_id);
        if let Ok(close) = encode_frame(KIND_CLOSE, stream_id, b"") {
            let _ = conn.tx.try_send(close);
        }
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
        *self.gateway_url.write().expect("gateway_url") = Some(gateway_origin.clone());
        let ws_url = format!(
            "{}/api/gateway/attach",
            gateway_origin
                .replacen("https://", "wss://", 1)
                .replacen("http://", "ws://", 1)
        );
        let mut backoff = Duration::from_secs(1);
        loop {
            match self.run_once(&node, &ws_url).await {
                Ok(()) => {
                    backoff = Duration::from_secs(1);
                }
                Err(error) => {
                    tracing::debug!(event = "gateway.attach_retry", url = %ws_url, %error, "outbound gateway attach retrying");
                }
            }
            *self.conn.write().expect("conn") = None;
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }
    }

    async fn run_once(&self, node: &Arc<Runtime>, ws_url: &str) -> Result<()> {
        let (ws, _) =
            tokio::time::timeout(HANDSHAKE_TIMEOUT, tokio_tungstenite::connect_async(ws_url))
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
        tracing::info!(event = "gateway.attached", url = %ws_url, gateway = %challenge.gateway_id);
        node.wake_sync_all();

        let writer = tokio::spawn(async move {
            let mut ping = tokio::time::interval(KEEPALIVE_INTERVAL);
            ping.tick().await;
            loop {
                tokio::select! {
                    biased;
                    frame = out_rx.recv() => match frame {
                        Some(bytes) => {
                            if ws_tx.send(TungMessage::Binary(bytes.into())).await.is_err() {
                                return;
                            }
                        }
                        None => {
                            let _ = ws_tx.send(TungMessage::Close(None)).await;
                            return;
                        }
                    },
                    _ = ping.tick() => {
                        if ws_tx.send(TungMessage::Ping(Vec::new().into())).await.is_err() {
                            return;
                        }
                    }
                }
            }
        });

        let discover_node = node.clone();
        let discover_conn = conn.clone();
        let discover_task = tokio::spawn(async move {
            let mut tick = tokio::time::interval(DISCOVER_INTERVAL);
            loop {
                tick.tick().await;
                if let Ok((_, peers)) = discover_node.member_peers().await
                    && !peers.is_empty()
                {
                    if let Ok(reply) = discover_node.gateway_client.discover(&peers).await {
                        for online in reply.online {
                            discover_node.wake_sync(&online);
                        }
                    }
                }
                if discover_conn.tx.is_closed() {
                    return;
                }
            }
        });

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

        discover_task.abort();
        writer.abort();
        conn.fail_all();
        *self.conn.write().expect("conn") = None;
        result
    }
}

fn handle_client_inbound(node: &Arc<Runtime>, conn: &Arc<ClientConn>, bytes: &[u8]) -> Result<()> {
    let (kind, stream_id, payload) = decode_frame(bytes)?;
    match kind {
        KIND_OPEN_MCP => {
            let request: Value =
                serde_json::from_slice(payload).context("invalid forwarded MCP JSON")?;
            let node = node.clone();
            let tx = conn.tx.clone();
            tokio::spawn(async move {
                let response =
                    match crate::api::mcp::handle_forwarded_mcp_request(&node, request).await {
                        Ok(value) => value,
                        Err(error) => json!({
                            "status": 500,
                            "message": crate::logging::scrub(&error.to_string()),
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
            let (in_tx, in_rx) = mpsc::channel(STREAM_QUEUE_DEPTH);
            {
                let mut streams = conn.streams.lock().expect("streams");
                if streams.len() >= MAX_STREAMS_PER_NODE {
                    let _ = conn
                        .tx
                        .try_send(encode_frame(KIND_CLOSE, stream_id, b"node_busy")?);
                    return Ok(());
                }
                streams.insert(stream_id, in_tx);
            }
            let stream = GatewayClientStream {
                stream_id,
                tx: conn.tx.clone(),
                rx: in_rx,
                closed: false,
            };
            let node = node.clone();
            tokio::spawn(async move {
                if let Err(error) = crate::client::serve_gateway_socket(node, stream).await {
                    tracing::debug!(event = "gateway.client_closed", %error);
                }
            });
        }
        KIND_OPEN_PEER => {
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
            let (in_tx, in_rx) = mpsc::channel(STREAM_QUEUE_DEPTH);
            {
                let mut streams = conn.streams.lock().expect("streams");
                if streams.len() >= MAX_STREAMS_PER_NODE {
                    let _ = conn
                        .tx
                        .try_send(encode_frame(KIND_CLOSE, stream_id, b"node_busy")?);
                    return Ok(());
                }
                streams.insert(stream_id, in_tx);
            }
            let node = node.clone();
            let conn = conn.clone();
            tokio::spawn(async move {
                let res =
                    serve_inbound_peer(&node, &conn.tx, stream_id, &source_id, alpn, in_rx).await;
                conn.streams.lock().expect("streams").remove(&stream_id);
                if let Ok(close) = encode_frame(KIND_CLOSE, stream_id, b"") {
                    let _ = conn.tx.try_send(close);
                }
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
            if let Some(tx) = tx {
                if tx.try_send(Some(payload.to_vec())).is_err() {
                    conn.streams.lock().expect("streams").remove(&stream_id);
                    let _ = tx.try_send(None);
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
    mut in_rx: mpsc::Receiver<Option<Vec<u8>>>,
) -> Result<()> {
    let prologue = peer_noise_prologue(alpn);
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
    let mut channel = hs.finish().map_err(|e| anyhow!("{e}"))?;

    let req_bytes = read_noise_message(&mut channel, &mut in_rx).await?;
    let request: Value = serde_json::from_slice(&req_bytes).context("invalid peer JSON request")?;
    let envelope = match node
        .handle_gateway_peer_request(alpn, source_id, &request)
        .await
    {
        Ok(result) => json!({ "result": result }),
        Err(error) => json!({ "error": format!("{error:#}") }),
    };
    let resp_bytes = serde_json::to_vec(&envelope)?;
    for rec in channel
        .seal_message(&resp_bytes)
        .map_err(|e| anyhow!("{e}"))?
    {
        out_tx
            .send(encode_frame(KIND_DATA, stream_id, &rec)?)
            .await
            .map_err(|_| anyhow!("gateway disconnected"))?;
    }
    Ok(())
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

    async fn spawn_test_node(
        label: &str,
        forwarding_any: bool,
        gateway_url: Option<String>,
    ) -> Result<(
        Arc<Runtime>,
        std::path::PathBuf,
        Option<(String, tokio::task::JoinHandle<()>)>,
    )> {
        let dir = std::env::temp_dir().join(format!(
            "vibeface-gw-test-{label}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        config::private_dir(&dir)?;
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
            &dir.join("data-epoch.json"),
            &serde_json::to_vec(&json!({"data_epoch": config::DATA_EPOCH}))?,
        )?;
        config::private_write(&dir.join("identity.json"), &serde_json::to_vec(&identity)?)?;
        cfg.save(&dir)?;
        let node = Arc::new(Runtime::open(&dir).await?);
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

        let bad_alpn = encode_open_peer(&id, net::MCP)?;
        assert!(decode_open_peer(&bad_alpn).is_err());
        Ok(())
    }

    #[test]
    fn effective_gateway_honors_explicit_disable_custom_and_public_default() {
        let mut cfg = net::NetworkConfig::default();
        assert_eq!(cfg.effective_gateway(false), None);

        cfg.mesh.enabled = true;
        cfg.mesh.network = net::mesh::DEFAULT_NETWORK.to_owned();
        assert!(cfg.effective_gateway(false).is_some());
        assert_eq!(cfg.effective_gateway(true), None);

        cfg.gateway = Some(String::new());
        assert_eq!(cfg.effective_gateway(false), None);

        cfg.gateway = Some("https://gw.example.com/".to_owned());
        assert_eq!(
            cfg.effective_gateway(false).as_deref(),
            Some("https://gw.example.com")
        );
    }

    #[tokio::test]
    async fn gateway_attach_rejects_non_public_and_bad_signatures() -> Result<()> {
        let (priv_node, priv_dir, priv_srv) = spawn_test_node("priv", false, None).await?;
        let priv_site = Site::parse(&priv_node.config.public_url)?;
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
        drop(priv_site);
        drop(priv_srv);

        let (gw, gw_dir, Some((gw_origin, gw_handle))) =
            spawn_test_node("gw-auth", true, None).await?
        else {
            unreachable!()
        };
        let ws_url = format!(
            "{}/api/gateway/attach",
            gw_origin.replace("http://", "ws://")
        );
        let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await?;
        let Some(Ok(TungMessage::Text(challenge_text))) = ws.next().await else {
            bail!("missing challenge");
        };
        let challenge: ChallengeMsg = serde_json::from_str(&challenge_text)?;
        let rogue = LocalIdentity::generate();
        let bad_reg = json!({
            "type": "register",
            "device_id": rogue.device_id()?,
            "ts_ms": now_ms(),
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
            "bad sig must close socket: {closed:?}"
        );
        assert_eq!(gw.gateway_hub.attached_count(), 0);
        let _ = challenge;

        gw_handle.abort();
        let _ = std::fs::remove_dir_all(&priv_dir);
        let _ = std::fs::remove_dir_all(&gw_dir);
        Ok(())
    }

    #[tokio::test]
    async fn gateway_attach_forwards_mcp_discover_and_e2e_sync_without_disk_state() -> Result<()> {
        let (gw, gw_dir, Some((gw_origin, gw_handle))) =
            spawn_test_node("gw-full", true, None).await?
        else {
            unreachable!()
        };
        let (node_a, dir_a, _) = spawn_test_node("node-a", false, Some(gw_origin.clone())).await?;
        let (node_b, dir_b, _) = spawn_test_node("node-b", false, Some(gw_origin.clone())).await?;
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

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !(gw.gateway_hub.is_attached(&id_a)
            && gw.gateway_hub.is_attached(&id_b)
            && node_a.gateway_client.is_connected()
            && node_b.gateway_client.is_connected())
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "nodes did not attach in time"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // 1. Discovery finds peer B online.
        let discovered = node_a
            .gateway_client
            .discover(&[id_b.clone(), "00".repeat(32)])
            .await?;
        assert_eq!(discovered.online, vec![id_b.clone()]);

        // 2. E2E-encrypted Noise SYNC request from A to B through the gateway.
        let hello = json!({"type": "hello", "network_id": network_id, "vector": {}});
        let (sync_res, sent) = node_a
            .gateway_client
            .peer_request(
                &node_a.identity,
                &id_b,
                net::SYNC,
                &hello,
                Duration::from_secs(5),
            )
            .await;
        assert!(sent);
        let reply = sync_res?;
        assert_eq!(reply["network_id"].as_str(), Some(network_id.as_str()));

        // 3. MCP forwarding over the outbound attach WebSocket (no iroh needed).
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

        // 4. Gateway keeps zero MCP/user state files on disk.
        let entries: Vec<String> = std::fs::read_dir(&gw_dir)?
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
        let _ = std::fs::remove_dir_all(&gw_dir);
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
        Ok(())
    }
}
