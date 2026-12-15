//! Native outbound transport used by the Rust client and the mobile FFI adapter: direct
//! addresses and, when given, the Node's relay, with iroh choosing the path.

use std::{
    collections::{HashMap, VecDeque},
    fmt,
    sync::Arc,
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayConfig, RelayMap, RelayMode, RelayUrl, TransportAddr,
    endpoint::{BindError, Connection, RecvStream, SendStream, presets},
};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use vibeface_protocol::client_frame::{
    ALPN, FrameKind, HEADER_BYTES, decode_header, encode_header,
};
use vibeface_secure as secure;

pub use vibeface_protocol::client_frame::MAX_PAYLOAD_BYTES as MAX_FRAME_BYTES;

const MAX_MESSAGE_RECORDS: usize =
    (secure::MAX_APPLICATION_MESSAGE + 4).div_ceil(secure::RECORD_PLAINTEXT);
/// A held grant this close to expiry gives way to a newer one. Iroh reads a relay's credential
/// only when it starts the relay connection, so replacing it reconnects every session on the
/// relay; doing it within this window keeps that to once a grant, before a roam needs it.
const RENEW_BEFORE_MS: u64 = 3_600_000;
const DRAIN_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_QUEUED_FRAMES: usize = MAX_MESSAGE_RECORDS + 1;
const MAX_QUEUED_BYTES: usize = secure::MAX_APPLICATION_MESSAGE
    + 4
    + MAX_MESSAGE_RECORDS * (16 + HEADER_BYTES)
    + MAX_FRAME_BYTES
    + HEADER_BYTES;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LanError {
    Backpressure,
    Closed,
    FrameTooLarge,
    UnknownFrame,
    NoAddress,
    TimedOut,
    InvalidDeviceId(String),
    InvalidRelay(String),
    Transport(String),
}

impl fmt::Display for LanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backpressure => f.write_str("stream backpressure limit reached"),
            Self::Closed => f.write_str("stream closed"),
            Self::FrameTooLarge => f.write_str("frame too large"),
            Self::UnknownFrame => f.write_str("unknown frame"),
            Self::NoAddress => f.write_str("no address or relay for the Node"),
            Self::TimedOut => f.write_str("connection to the Node timed out"),
            Self::InvalidDeviceId(error) | Self::InvalidRelay(error) | Self::Transport(error) => {
                f.write_str(error)
            }
        }
    }
}
impl std::error::Error for LanError {}

/// The Node's relay and the grant it signed for this endpoint, which its relay needs from a
/// device outside the personal network.
#[derive(Clone, Copy, Debug)]
pub struct RelayHint<'a> {
    pub url: &'a str,
    pub token: Option<&'a str>,
}

/// Maximum distinct relays retained on a long-lived `LanEndpoint`.
const MAX_RELAYS: usize = 32;

#[derive(Default)]
struct RelayCache {
    entries: HashMap<RelayUrl, Option<String>>,
    order: VecDeque<RelayUrl>,
}

impl RelayCache {
    fn get(&self, url: &RelayUrl) -> Option<&Option<String>> {
        self.entries.get(url)
    }

    fn touch(&mut self, url: &RelayUrl) {
        if self.entries.contains_key(url) {
            self.order.retain(|existing| existing != url);
            self.order.push_back(url.clone());
        }
    }

    fn upsert(&mut self, url: RelayUrl, token: Option<String>, max_relays: usize) -> Vec<RelayUrl> {
        self.order.retain(|existing| existing != &url);
        self.entries.insert(url.clone(), token);
        self.order.push_back(url.clone());
        let mut evicted = Vec::new();
        while self.entries.len() > max_relays {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if oldest == url {
                self.order.push_back(oldest);
                break;
            }
            if self.entries.remove(&oldest).is_some() {
                evicted.push(oldest);
            }
        }
        evicted
    }
}

/// One endpoint for every dial, so iroh can move live connections to a new path when the
/// phone changes networks.
#[derive(Clone)]
pub struct LanEndpoint {
    endpoint: Endpoint,
    /// The credential each relay in the map was given; iroh reads it when it first connects.
    relays: Arc<Mutex<RelayCache>>,
}

impl LanEndpoint {
    pub async fn bind() -> Result<Self, BindError> {
        // The port mapper is not compiled into this minimal iroh, and the App Store build keeps
        // it out; holepunching through the relay still works without it.
        Ok(Self {
            endpoint: Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Custom(RelayMap::empty()))
                .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
                .bind()
                .await?,
            relays: Default::default(),
        })
    }

    #[cfg(test)]
    fn from_endpoint(endpoint: Endpoint) -> Self {
        Self {
            endpoint,
            relays: Default::default(),
        }
    }

    /// The device ID of this endpoint's key, which a Node's relay grant names.
    pub fn device_id(&self) -> String {
        hex_id(self.endpoint.id().as_bytes())
    }

    /// Tells iroh the network may have changed, so it rebinds and finds its paths again.
    pub async fn network_change(&self) {
        self.endpoint.network_change().await;
    }

    /// Makes `relay` this endpoint's relay with its grant. A held credential is replaced only
    /// once the relay turned it down, it expired, or it expires within `RENEW_BEFORE_MS`.
    async fn use_relay(&self, relay: RelayHint<'_>) -> Result<RelayUrl, LanError> {
        let url: RelayUrl = relay
            .url
            .parse()
            .map_err(|error| LanError::InvalidRelay(format!("invalid relay URL: {error}")))?;
        let token = relay.token.map(str::to_owned);
        let denied = {
            use iroh::Watcher as _;
            self.endpoint
                .home_relay_status()
                .get()
                .iter()
                .any(|status| status.url() == &url && status.auth_denied_reason().is_some())
        };
        let mut relays = self.relays.lock().await;
        let change = relay_change(relays.get(&url), &token, denied, now_ms());
        if let Some(change) = change {
            if let Some(reason) = change.reason() {
                // A relay connection keeps the credential it opened with, so a new one
                // reconnects it and drops every native session going through it.
                tracing::info!(event = "lan.relay_credential_replaced", %url, reason, "replacing the relay credential reconnects its sessions");
                self.endpoint.remove_relay(&url).await;
            }
            let config = RelayConfig::new(url.clone(), None);
            let config = match token.clone() {
                Some(token) => config.with_auth_token(token),
                None => config,
            };
            self.endpoint
                .insert_relay(url.clone(), Arc::new(config))
                .await;
            let evicted = relays.upsert(url.clone(), token, MAX_RELAYS);
            for old in evicted {
                self.endpoint.remove_relay(&old).await;
            }
        } else {
            relays.touch(&url);
        }
        Ok(url)
    }

    pub async fn connect(
        &self,
        device_id: &str,
        addrs: &[String],
        relay: Option<RelayHint<'_>>,
        timeout: Duration,
    ) -> Result<Arc<LanStream>, LanError> {
        secure::validate_device_id(device_id)
            .map_err(|error| LanError::InvalidDeviceId(error.to_string()))?;
        let id = device_id
            .parse::<EndpointId>()
            .map_err(|error| LanError::InvalidDeviceId(error.to_string()))?;
        let mut addrs: Vec<TransportAddr> = addrs
            .iter()
            .filter_map(|addr| addr.parse().ok())
            .map(TransportAddr::Ip)
            .collect();
        if let Some(relay) = relay {
            addrs.push(TransportAddr::Relay(self.use_relay(relay).await?));
        }
        if addrs.is_empty() {
            return Err(LanError::NoAddress);
        }
        let endpoint = self.endpoint.clone();
        let owner = self.clone();
        let dial = async move {
            let connection = endpoint
                .connect(EndpointAddr::from_parts(id, addrs), ALPN)
                .await
                .map_err(|error| LanError::Transport(error.to_string()))?;
            let (send, recv) = connection
                .open_bi()
                .await
                .map_err(|error| LanError::Transport(error.to_string()))?;
            Ok(LanStream::new(owner, connection, send, recv))
        };
        tokio::time::timeout(timeout, dial)
            .await
            .map_err(|_| LanError::TimedOut)?
    }
}

pub async fn lan_connect(
    device_id: &str,
    addrs: &[String],
    timeout: Duration,
) -> Result<Arc<LanStream>, LanError> {
    LanEndpoint::bind()
        .await
        .map_err(|error| LanError::Transport(error.to_string()))?
        .connect(device_id, addrs, None, timeout)
        .await
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// When a relay grant expires, read from its signed payload; `None` for a token that is not one.
fn grant_expiry_ms(token: &str) -> Option<u64> {
    use base64::Engine as _;
    let (payload, _) = token.split_once('.')?;
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    serde_json::from_slice::<serde_json::Value>(&payload).ok()?["expires_at_ms"].as_u64()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelayChange {
    /// The relay is new to this endpoint.
    Added,
    /// The relay turned the held credential down.
    Denied,
    /// The held grant expired.
    Expired,
    /// The held grant expires within `RENEW_BEFORE_MS`.
    Expiring,
}

impl RelayChange {
    /// Why the relay reconnects; `None` when nothing was connected with the old credential.
    fn reason(self) -> Option<&'static str> {
        match self {
            Self::Added => None,
            Self::Denied => Some("denied"),
            Self::Expired => Some("expired"),
            Self::Expiring => Some("expiring"),
        }
    }
}

/// Whether `token` replaces the `held` credential of a relay. Replacing one reconnects the
/// relay and every session on it, so a held one that admits for a while yet stays. A grant the
/// relay turned down is tried again even when it is the one offered: the Node may have refused
/// it over a passing error, and the app has no newer one until it asks, so each dial retries it
/// at most once.
fn relay_change(
    held: Option<&Option<String>>,
    token: &Option<String>,
    denied: bool,
    now_ms: u64,
) -> Option<RelayChange> {
    let Some(held) = held else {
        return Some(RelayChange::Added);
    };
    if held == token && (token.is_none() || !denied) {
        return None;
    }
    if denied {
        return Some(RelayChange::Denied);
    }
    let expires = held.as_deref().and_then(grant_expiry_ms)?;
    if expires <= now_ms {
        Some(RelayChange::Expired)
    } else if expires - now_ms < RENEW_BEFORE_MS {
        Some(RelayChange::Expiring)
    } else {
        None
    }
}

fn hex_id(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

struct QueuedFrame {
    header: [u8; HEADER_BYTES],
    data: Vec<u8>,
    _bytes: OwnedSemaphorePermit,
}
struct Outgoing {
    queue: mpsc::Sender<QueuedFrame>,
    bytes: Arc<Semaphore>,
}
impl Outgoing {
    fn new() -> (Self, mpsc::Receiver<QueuedFrame>) {
        let (queue, receiver) = mpsc::channel(MAX_QUEUED_FRAMES);
        (
            Self {
                queue,
                bytes: Arc::new(Semaphore::new(MAX_QUEUED_BYTES)),
            },
            receiver,
        )
    }
    fn send(&self, kind: FrameKind, data: Vec<u8>) -> Result<(), LanError> {
        let header = encode_header(kind, data.len()).map_err(|_| LanError::FrameTooLarge)?;
        let bytes = self
            .bytes
            .clone()
            .try_acquire_many_owned((data.len() + HEADER_BYTES) as u32)
            .map_err(|_| LanError::Backpressure)?;
        self.queue
            .try_send(QueuedFrame {
                header,
                data,
                _bytes: bytes,
            })
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => LanError::Backpressure,
                mpsc::error::TrySendError::Closed(_) => LanError::Closed,
            })
    }
    async fn send_wait(&self, kind: FrameKind, data: Vec<u8>) -> Result<(), LanError> {
        let header = encode_header(kind, data.len()).map_err(|_| LanError::FrameTooLarge)?;
        let bytes = tokio::select! {
            biased;
            permit = self.bytes.clone().acquire_many_owned((data.len() + HEADER_BYTES) as u32) =>
                permit.map_err(|_| LanError::Closed)?,
            _ = self.queue.closed() => return Err(LanError::Closed),
        };
        self.queue
            .send(QueuedFrame {
                header,
                data,
                _bytes: bytes,
            })
            .await
            .map_err(|_| LanError::Closed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanFrame {
    pub text: bool,
    pub data: Vec<u8>,
}

struct ParsedFrame {
    kind: FrameKind,
    data: Vec<u8>,
}
struct FrameReader {
    recv: RecvStream,
    header: [u8; HEADER_BYTES],
    header_read: usize,
    payload: Vec<u8>,
    payload_read: usize,
    decoded_kind: Option<std::result::Result<FrameKind, ()>>,
}
impl FrameReader {
    fn new(recv: RecvStream) -> Self {
        Self {
            recv,
            header: [0; HEADER_BYTES],
            header_read: 0,
            payload: Vec::new(),
            payload_read: 0,
            decoded_kind: None,
        }
    }
    async fn read_frame(&mut self) -> Result<Option<ParsedFrame>, LanError> {
        while self.header_read < HEADER_BYTES {
            match self.recv.read(&mut self.header[self.header_read..]).await {
                Ok(Some(0)) | Ok(None) => {
                    return if self.header_read == 0 {
                        Ok(None)
                    } else {
                        Err(LanError::Transport(format!(
                            "stream finished early ({} bytes read)",
                            self.header_read
                        )))
                    };
                }
                Ok(Some(read)) => self.header_read += read,
                Err(error) => return Err(LanError::Transport(error.to_string())),
            }
        }
        if self.decoded_kind.is_none() {
            let header = decode_header(self.header).map_err(|_| LanError::FrameTooLarge)?;
            self.payload = vec![0; header.payload_len()];
            self.decoded_kind = Some(header.kind().map_err(|_| ()));
        }
        while self.payload_read < self.payload.len() {
            match self.recv.read(&mut self.payload[self.payload_read..]).await {
                Ok(Some(0)) | Ok(None) => {
                    return Err(LanError::Transport(format!(
                        "stream finished early ({} bytes read)",
                        self.payload_read
                    )));
                }
                Ok(Some(read)) => self.payload_read += read,
                Err(error) => return Err(LanError::Transport(error.to_string())),
            }
        }
        // Resolve the tag only after consuming its payload. This keeps a complete unknown frame
        // recoverable so the next frame can still be read.
        let kind = self.decoded_kind.take().expect("decoded header");
        let data = std::mem::take(&mut self.payload);
        self.header_read = 0;
        self.payload_read = 0;
        Ok(Some(ParsedFrame {
            kind: kind.map_err(|_| LanError::UnknownFrame)?,
            data,
        }))
    }
}

pub struct LanStream {
    _endpoint: LanEndpoint,
    connection: Connection,
    outgoing: Outgoing,
    _owner: oneshot::Receiver<()>,
    incoming: Mutex<FrameReader>,
}
impl LanStream {
    fn new(
        endpoint: LanEndpoint,
        connection: Connection,
        mut send: SendStream,
        recv: RecvStream,
    ) -> Arc<Self> {
        let (outgoing, mut queue) = Outgoing::new();
        let writer = connection.clone();
        let (mut lifetime, owner) = oneshot::channel();
        let drain_endpoint = endpoint.endpoint.clone();
        tokio::spawn(async move {
            let _endpoint = drain_endpoint;
            loop {
                let next = tokio::select! {
                    next = queue.recv() => next,
                    _ = writer.closed() => return,
                };
                let Some(next) = next else { break };
                let mut write = std::pin::pin!(async {
                    send.write_all(&next.header).await.is_err()
                        || (!next.data.is_empty() && send.write_all(&next.data).await.is_err())
                });
                // Drain accepted frames after the last owner leaves, but bound a stalled peer.
                let failed = tokio::select! {
                    biased;
                    failed = &mut write => failed,
                    _ = lifetime.closed() => tokio::time::timeout(DRAIN_WRITE_TIMEOUT, write)
                        .await.unwrap_or(true),
                };
                if failed {
                    writer.close(1u32.into(), b"write failed");
                    return;
                }
            }
            // Keep the connection alive until QUIC acknowledges the tail or stops responding.
            if send.finish().is_ok() {
                let _ = tokio::time::timeout(DRAIN_WRITE_TIMEOUT, send.stopped()).await;
            }
        });
        Arc::new(Self {
            _endpoint: endpoint,
            connection,
            outgoing,
            _owner: owner,
            incoming: Mutex::new(FrameReader::new(recv)),
        })
    }
    pub fn send(&self, data: Vec<u8>) -> Result<(), LanError> {
        self.outgoing.send(FrameKind::Binary, data)
    }
    /// Wait for capacity without copying a sealed record.
    pub async fn send_wait(&self, data: Vec<u8>) -> Result<(), LanError> {
        self.outgoing.send_wait(FrameKind::Binary, data).await
    }
    pub async fn recv(&self) -> Result<Option<LanFrame>, LanError> {
        let mut incoming = self.incoming.lock().await;
        loop {
            let Some(frame) = incoming.read_frame().await? else {
                return Ok(None);
            };
            match frame.kind {
                FrameKind::Binary => {
                    return Ok(Some(LanFrame {
                        text: false,
                        data: frame.data,
                    }));
                }
                FrameKind::Text => {
                    return Ok(Some(LanFrame {
                        text: true,
                        data: frame.data,
                    }));
                }
                FrameKind::Ping => {
                    let _ = self.outgoing.send(FrameKind::Pong, frame.data);
                }
                FrameKind::Pong => {}
            }
        }
    }
    pub fn close(&self) {
        self.connection.close(0u32.into(), b"closed");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_held_credential_is_replaced_only_when_denied_or_near_expiry() {
        use super::RelayChange::*;
        use base64::Engine as _;
        let grant = |expires: u64| {
            let payload = format!(r#"{{"v":1,"expires_at_ms":{expires}}}"#);
            Some(format!(
                "{}.signature",
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload)
            ))
        };
        let now = 1_000_000_000;
        let newer = grant(now + 24 * 3_600_000);
        let change =
            |held: Option<String>, denied| super::relay_change(Some(&held), &newer, denied, now);
        assert_eq!(super::relay_change(None, &newer, false, now), Some(Added));
        assert_eq!(change(newer.clone(), false), None, "the same credential");
        assert_eq!(
            change(newer.clone(), true),
            Some(Denied),
            "the same credential, turned down"
        );
        assert_eq!(
            super::relay_change(Some(&None), &None, true, now),
            None,
            "no credential to try again"
        );
        assert_eq!(
            change(grant(now + 1_800_000), false),
            Some(Expiring),
            "30 minutes left"
        );
        assert_eq!(
            change(grant(now + 10 * 3_600_000), false),
            None,
            "10 hours left"
        );
        assert_eq!(change(grant(now + 1_800_000), true), Some(Denied));
        assert_eq!(change(Some("operator-token".into()), true), Some(Denied));
        assert_eq!(change(Some("operator-token".into()), false), None);
        assert_eq!(change(grant(now), false), Some(Expired));
        assert_eq!(change(None, false), None, "a relay that admits without one");
        assert_eq!(Added.reason(), None, "nothing to disconnect");
    }

    #[test]
    fn relay_cache_evicts_least_recently_used_relays() {
        let mut cache = RelayCache::default();
        let url = |i: usize| {
            format!("https://relay-{i}.example")
                .parse::<RelayUrl>()
                .unwrap()
        };
        assert!(cache.upsert(url(0), Some("t0".into()), 3).is_empty());
        assert!(cache.upsert(url(1), Some("t1".into()), 3).is_empty());
        assert!(cache.upsert(url(2), Some("t2".into()), 3).is_empty());
        // Touch relay 0 so relay 1 becomes least recently used.
        cache.touch(&url(0));
        let evicted = cache.upsert(url(3), Some("t3".into()), 3);
        assert_eq!(evicted, vec![url(1)]);
        assert_eq!(cache.entries.len(), 3);
        assert!(cache.get(&url(0)).is_some());
        assert!(cache.get(&url(1)).is_none());
        assert!(cache.get(&url(2)).is_some());
        assert!(cache.get(&url(3)).is_some());
    }

    #[tokio::test]
    async fn use_relay_caps_relay_map_and_removes_evicted_relays_from_endpoint() {
        let lan = LanEndpoint::bind().await.unwrap();
        let url = |i: usize| format!("https://relay-{i}.example");
        for i in 0..(MAX_RELAYS + 5) {
            lan.use_relay(RelayHint {
                url: &url(i),
                token: None,
            })
            .await
            .unwrap();
        }
        {
            let relays = lan.relays.lock().await;
            assert_eq!(relays.entries.len(), MAX_RELAYS);
            assert_eq!(relays.order.len(), MAX_RELAYS);
            for i in 0..5 {
                let old: RelayUrl = url(i).parse().unwrap();
                assert!(relays.get(&old).is_none());
            }
        }
        // Evicted relays were already removed from iroh's RelayMap; retained relays are still present.
        let evicted_url: RelayUrl = url(0).parse().unwrap();
        let kept_url: RelayUrl = url(MAX_RELAYS + 4).parse().unwrap();
        assert!(lan.endpoint.remove_relay(&evicted_url).await.is_none());
        assert!(lan.endpoint.remove_relay(&kept_url).await.is_some());
    }

    use super::*;
    use iroh::{
        SecretKey,
        endpoint::{RecvStream, SendStream},
    };
    use std::net::Ipv4Addr;

    const CONTEXT: &[u8] = b"vibeface:client:v1";
    #[test]
    fn outgoing_queue_holds_a_maximum_message_without_a_writer() {
        let (outgoing, mut queue) = Outgoing::new();
        outgoing
            .send(FrameKind::Pong, vec![0; MAX_FRAME_BYTES])
            .unwrap();
        let message_bytes = secure::MAX_APPLICATION_MESSAGE + 4;
        let full_records = message_bytes / secure::RECORD_PLAINTEXT;
        let remainder = message_bytes % secure::RECORD_PLAINTEXT;
        for _ in 0..full_records {
            outgoing
                .send(FrameKind::Binary, vec![0; secure::RECORD_PLAINTEXT + 16])
                .unwrap();
        }
        outgoing
            .send(FrameKind::Binary, vec![0; remainder + 16])
            .unwrap();
        assert_eq!(outgoing.bytes.available_permits(), 0);
        assert!(matches!(
            outgoing.send(FrameKind::Binary, vec![]),
            Err(LanError::Backpressure)
        ));
        while queue.try_recv().is_ok() {}
        assert_eq!(outgoing.bytes.available_permits(), MAX_QUEUED_BYTES);
    }

    #[tokio::test]
    async fn full_frame_queue_returns_unused_byte_budget() {
        let (outgoing, mut queue) = Outgoing::new();
        for _ in 0..MAX_QUEUED_FRAMES {
            outgoing.send(FrameKind::Binary, vec![]).unwrap();
        }
        let remaining = outgoing.bytes.available_permits();
        assert!(remaining > HEADER_BYTES);
        assert_eq!(
            outgoing.send(FrameKind::Binary, vec![1]),
            Err(LanError::Backpressure)
        );
        assert_eq!(outgoing.bytes.available_permits(), remaining);
        tokio::select! {
            biased;
            _ = outgoing.send_wait(FrameKind::Binary, vec![1]) => panic!("queue is full"),
            _ = std::future::ready(()) => {}
        }
        assert_eq!(outgoing.bytes.available_permits(), remaining);
        let data = vec![2];
        let ptr = data.as_ptr();
        let (result, ()) = tokio::join!(biased;
            outgoing.send_wait(FrameKind::Binary, data),
            async { assert!(queue.try_recv().unwrap().data.is_empty()); }
        );
        result.unwrap();
        for _ in 1..MAX_QUEUED_FRAMES {
            assert!(queue.try_recv().unwrap().data.is_empty());
        }
        let last = queue.try_recv().unwrap();
        assert_eq!(last.data, [2]);
        assert_eq!(last.data.as_ptr(), ptr);
        drop(last);
        assert_eq!(outgoing.bytes.available_permits(), MAX_QUEUED_BYTES);
    }

    #[tokio::test]
    async fn outgoing_queue_bounds_bytes_and_releases_dropped_frames() {
        let (outgoing, mut queue) = Outgoing::new();
        assert!(matches!(
            outgoing.send(FrameKind::Binary, vec![0; MAX_FRAME_BYTES + 1]),
            Err(LanError::FrameTooLarge)
        ));
        let frame_size = MAX_FRAME_BYTES + HEADER_BYTES;
        for _ in 0..MAX_QUEUED_BYTES / frame_size {
            outgoing
                .send(FrameKind::Binary, vec![0; MAX_FRAME_BYTES])
                .unwrap();
        }
        assert!(matches!(
            outgoing.send(FrameKind::Binary, vec![0; MAX_FRAME_BYTES]),
            Err(LanError::Backpressure)
        ));
        let (sent, ()) = tokio::join!(biased;
            outgoing.send_wait(FrameKind::Binary, vec![0; MAX_FRAME_BYTES]),
            async { drop(queue.try_recv().unwrap()); }
        );
        sent.unwrap();
        drop(queue);
        assert_eq!(outgoing.bytes.available_permits(), MAX_QUEUED_BYTES);
    }

    #[tokio::test]
    async fn waiting_for_bytes_observes_receiver_close_with_a_write_in_flight() {
        let (outgoing, queue) = Outgoing::new();
        let held = outgoing
            .bytes
            .try_acquire_many(MAX_QUEUED_BYTES as u32)
            .unwrap();
        assert_eq!(
            outgoing
                .send_wait(FrameKind::Binary, vec![0; MAX_FRAME_BYTES + 1])
                .await,
            Err(LanError::FrameTooLarge)
        );
        let mut send = std::pin::pin!(outgoing.send_wait(FrameKind::Binary, vec![1]));
        tokio::select! {
            biased;
            _ = &mut send => panic!("byte budget exhausted"),
            _ = std::future::ready(()) => {}
        }
        drop(queue);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), send)
                .await
                .unwrap(),
            Err(LanError::Closed)
        );
        drop(held);
        assert_eq!(outgoing.bytes.available_permits(), MAX_QUEUED_BYTES);
    }

    async fn loopback_endpoints() -> (Endpoint, Endpoint) {
        let server = Endpoint::builder(presets::Minimal)
            .alpns(vec![ALPN.to_vec()])
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr((std::net::Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .bind()
            .await
            .unwrap();
        let client = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr((std::net::Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .bind()
            .await
            .unwrap();
        (server, client)
    }

    async fn loopback_node(secret_key: SecretKey) -> Endpoint {
        Endpoint::builder(presets::Minimal)
            .secret_key(secret_key)
            .alpns(vec![ALPN.to_vec()])
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .bind()
            .await
            .unwrap()
    }

    async fn write_binary(send: &mut SendStream, data: &[u8]) {
        let header = encode_header(FrameKind::Binary, data.len()).unwrap();
        send.write_all(&header).await.unwrap();
        if !data.is_empty() {
            send.write_all(data).await.unwrap();
        }
    }

    async fn read_wire_frame(recv: &mut RecvStream) -> (FrameKind, Vec<u8>) {
        let mut raw = [0; HEADER_BYTES];
        recv.read_exact(&mut raw).await.unwrap();
        let header = decode_header(raw).unwrap();
        let mut data = vec![0; header.payload_len()];
        recv.read_exact(&mut data).await.unwrap();
        (header.kind().unwrap(), data)
    }

    fn node_id(seed: &[u8; 32]) -> String {
        hex::encode(SecretKey::from_bytes(seed).public().as_bytes())
    }

    #[tokio::test]
    async fn a_noise_session_runs_over_a_direct_stream() {
        tokio::time::timeout(Duration::from_secs(20), async {
            let node = secure::Identity::generate().unwrap();
            let seed: [u8; 32] = hex::decode(node.secret_hex()).unwrap().try_into().unwrap();
            let server = loopback_node(SecretKey::from_bytes(&seed)).await;
            let address = server.bound_sockets()[0].to_string();
            let serving = tokio::spawn(async move {
                let connection = loop {
                    let incoming = server.accept().await.unwrap();
                    if let Ok(connection) = incoming.await {
                        break connection;
                    }
                };
                let (mut send, mut recv) = connection.accept_bi().await.unwrap();
                let mut handshake = secure::Handshake::signed(false, &node, None, CONTEXT).unwrap();
                let (kind, first) = read_wire_frame(&mut recv).await;
                assert_eq!(kind, FrameKind::Binary);
                handshake.read(&first).unwrap();
                write_binary(&mut send, &handshake.write(&[]).unwrap()).await;
                let (kind, last) = read_wire_frame(&mut recv).await;
                assert_eq!(kind, FrameKind::Binary);
                handshake.read(&last).unwrap();
                let mut channel = handshake.finish().unwrap();
                send.write_all(&[2, 0, 0, 0, 0]).await.unwrap();
                let (kind, pong) = read_wire_frame(&mut recv).await;
                assert_eq!(kind, FrameKind::Pong);
                assert!(pong.is_empty());
                for record in channel.seal_message(b"reply").unwrap() {
                    write_binary(&mut send, &record).await;
                }
                send.write_all(&[
                    3, 0, 0, 0, 1, 0xff, 1, 0, 0, 0, 1, 0xff, 4, 0, 0, 0, 1, 0xff, 0, 0, 0, 0, 0,
                ])
                .await
                .unwrap();
                send.finish().unwrap();
                connection.closed().await;
            });

            let phone = secure::Identity::generate().unwrap();
            let unreachable = lan_connect(
                phone.device_id().as_str(),
                std::slice::from_ref(&address),
                Duration::from_secs(2),
            )
            .await;
            assert!(unreachable.is_err(), "another device key must not answer");
            let target = node_id(&seed);
            let stream = lan_connect(&target, &[address], Duration::from_secs(5))
                .await
                .unwrap();
            let mut client =
                secure::Handshake::signed(true, &phone, Some(target.clone()), CONTEXT).unwrap();
            client
                .set_proof(
                    phone.device_id().as_str(),
                    &phone.sign_message(&client.signing_bytes()),
                )
                .unwrap();
            stream.send(client.write(&[]).unwrap()).unwrap();
            let reply = stream.recv().await.unwrap().unwrap();
            assert!(!reply.text);
            client.read(&reply.data).unwrap();
            stream.send(client.write(&[]).unwrap()).unwrap();
            let mut channel = client.finish().unwrap();
            let record = stream.recv().await.unwrap().unwrap();
            assert_eq!(
                channel.open_record(&record.data).unwrap(),
                Some(b"reply".to_vec())
            );
            let text = stream.recv().await.unwrap().unwrap();
            assert!(text.text);
            assert_eq!(text.data, [0xff]);
            assert!(matches!(stream.recv().await, Err(LanError::UnknownFrame)));
            let empty = stream.recv().await.unwrap().unwrap();
            assert!(!empty.text);
            assert!(empty.data.is_empty());
            assert!(stream.recv().await.unwrap().is_none());
            stream.close();
            serving.await.unwrap();
        })
        .await
        .expect("direct stream fixture timed out");
    }

    #[tokio::test]
    async fn read_frame_rejects_partial_and_overlarge_frames() {
        let (server, client) = loopback_endpoints().await;
        let address =
            EndpointAddr::from_parts(server.id(), [TransportAddr::Ip(server.bound_sockets()[0])]);
        let (dialed, accepted) = tokio::join!(client.connect(address, ALPN), async {
            server.accept().await.unwrap().await
        },);
        let dialed = dialed.unwrap();
        let accepted = accepted.unwrap();
        for (wire, expected) in [
            (&[0, 0][..], "stream finished early (2 bytes read)"),
            (
                &[4, 0, 0, 0, 2, 0xff][..],
                "stream finished early (1 bytes read)",
            ),
            (&[4, 0, 16, 0, 1][..], "frame too large"),
        ] {
            let (mut send, _) = dialed.open_bi().await.unwrap();
            send.write_all(wire).await.unwrap();
            send.finish().unwrap();
            let (_, recv) = accepted.accept_bi().await.unwrap();
            let mut reader = FrameReader::new(recv);
            let result = reader.read_frame().await;
            if expected == "frame too large" {
                assert!(matches!(result, Err(LanError::FrameTooLarge)));
            } else {
                assert!(matches!(result, Err(LanError::Transport(reason)) if reason == expected));
            }
        }
    }

    async fn loopback_stream() -> (Endpoint, Connection, Arc<LanStream>) {
        let (server, client) = loopback_endpoints().await;
        let address =
            EndpointAddr::from_parts(server.id(), [TransportAddr::Ip(server.bound_sockets()[0])]);
        let (dialed, accepted) = tokio::join!(client.connect(address, ALPN), async {
            server.accept().await.unwrap().await
        });
        let dialed = dialed.unwrap();
        let accepted = accepted.unwrap();
        let (send, recv) = dialed.open_bi().await.unwrap();
        let stream = LanStream::new(LanEndpoint::from_endpoint(client), dialed, send, recv);
        (server, accepted, stream)
    }

    #[tokio::test]
    #[ignore = "fills the QUIC receive window and waits out the drain timeout"]
    async fn dropping_the_last_owner_reclaims_a_stalled_writer() {
        tokio::time::timeout(Duration::from_secs(20), async {
            let (_server, peer, stream) = loopback_stream().await;
            stream.send(vec![1]).unwrap();
            let (_send, _unread) = peer.accept_bi().await.unwrap();
            let _shared_endpoint = stream._endpoint.clone();
            let bytes = stream.outgoing.bytes.clone();
            for _ in 0..64 {
                let send = stream.send_wait(vec![0; MAX_FRAME_BYTES]);
                match tokio::time::timeout(Duration::from_secs(1), send).await {
                    Ok(result) => result.unwrap(),
                    Err(_) => break,
                }
            }
            assert!(bytes.available_permits() < MAX_FRAME_BYTES + HEADER_BYTES);
            drop(stream);
            let _all = bytes.acquire_many(MAX_QUEUED_BYTES as u32).await.unwrap();
        })
        .await
        .expect("abandoned writer retained queued frames");
    }

    #[tokio::test]
    async fn dropping_the_last_owner_drains_accepted_frames() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (_server, accepted, stream) = loopback_stream().await;
            stream.send_wait(vec![1]).await.unwrap();
            stream.send(vec![2]).unwrap();
            drop(stream);
            let (_send, mut recv) = accepted.accept_bi().await.unwrap();
            for byte in [1, 2] {
                assert_eq!(
                    read_wire_frame(&mut recv).await,
                    (FrameKind::Binary, vec![byte])
                );
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn cancelling_a_partial_frame_preserves_the_next_read() {
        let (server, client) = loopback_endpoints().await;
        let address =
            EndpointAddr::from_parts(server.id(), [TransportAddr::Ip(server.bound_sockets()[0])]);
        let (dialed, accepted) = tokio::join!(client.connect(address, ALPN), async {
            server.accept().await.unwrap().await
        },);
        let dialed = dialed.unwrap();
        let accepted = accepted.unwrap();
        let (mut client_send, client_recv) = dialed.open_bi().await.unwrap();
        client_send.write_all(&[0, 0, 0, 0, 0]).await.unwrap();
        let (mut server_send, _) = accepted.accept_bi().await.unwrap();
        let stream = LanStream::new(
            LanEndpoint::from_endpoint(client),
            dialed,
            client_send,
            client_recv,
        );
        server_send.write_all(&[0, 0, 0, 0, 2, 0xaa]).await.unwrap();
        let pending = tokio::spawn({
            let stream = stream.clone();
            async move { stream.recv().await }
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(
                !pending.is_finished(),
                "partial frame unexpectedly completed"
            );
        })
        .await
        .expect("partial frame guard timed out");
        pending.abort();
        server_send.write_all(&[0xbb, 0, 0, 0, 0, 0]).await.unwrap();
        server_send.finish().unwrap();
        let frame = stream.recv().await.unwrap().unwrap();
        assert_eq!(frame.data, [0xaa, 0xbb]);
        assert!(stream.recv().await.unwrap().unwrap().data.is_empty());
    }
}
