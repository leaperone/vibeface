//! Limits on `vibeface/join/1` carried over the gateway. Any attached device may open such a
//! stream, so the gateway bounds how many run, how often they open and how much each carries,
//! apart from the budget member traffic uses. The entry Node still checks the invite itself.

use super::*;

/// Join streams the whole gateway forwards at once.
pub(super) const MAX_GATEWAY_JOIN_STREAMS: usize = 128;
/// Join streams one attached Node may have open, in either direction.
pub(super) const MAX_JOIN_STREAMS_PER_NODE: usize = 8;
const JOIN_WINDOW: Duration = Duration::from_secs(60);
/// A waiting joiner polls every two seconds, so 30 opens a minute.
pub(super) const JOIN_OPENS_PER_ADDRESS: u32 = 240;
pub(super) const JOIN_OPENS_PER_TARGET: u32 = 600;
const MAX_JOIN_RATE_KEYS: usize = 8192;
/// What the joiner may send on one stream: handshake and one request.
pub(super) const MAX_JOIN_REQUEST_BYTES: usize = 8 * 1024;
/// What the entry may answer on one stream: the membership history and addresses once approved.
pub(super) const MAX_JOIN_REPLY_BYTES: usize = 3 * 1024 * 1024;
/// Join streams one entry Node answers at once, and from one device.
pub(super) const MAX_INBOUND_JOIN_STREAMS: usize = 8;
pub(super) const MAX_INBOUND_JOIN_STREAMS_PER_SOURCE: usize = 2;
/// Handshake, request and reply of one join stream.
pub(super) const JOIN_STREAM_LIFETIME: Duration = Duration::from_secs(20);

/// The bytes one side of a join stream may still send.
pub(super) struct JoinBudget {
    remaining: usize,
    _slot: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl JoinBudget {
    pub(super) fn charge(&mut self, bytes: usize) -> bool {
        // Empty frames still cost a queue slot.
        match self.remaining.checked_sub(bytes.max(64)) {
            Some(left) => {
                self.remaining = left;
                true
            }
            None => false,
        }
    }
}

pub(super) fn join_streams(streams: &HashMap<u32, HubRoute>) -> usize {
    streams
        .values()
        .filter(|route| matches!(route, HubRoute::Peer { join: Some(_), .. }))
        .count()
}

struct Window {
    started: Instant,
    addresses: HashMap<IpAddr, u32>,
    targets: HashMap<String, u32>,
}

pub(super) struct JoinGate {
    slots: Arc<Semaphore>,
    window: Mutex<Window>,
}

impl Default for JoinGate {
    fn default() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(MAX_GATEWAY_JOIN_STREAMS)),
            window: Mutex::new(Window {
                started: Instant::now(),
                addresses: HashMap::new(),
                targets: HashMap::new(),
            }),
        }
    }
}

fn count<K: std::hash::Hash + Eq>(counts: &mut HashMap<K, u32>, key: K, max: u32) -> bool {
    if counts.len() >= MAX_JOIN_RATE_KEYS && !counts.contains_key(&key) {
        return false;
    }
    let used = counts.entry(key).or_default();
    if *used >= max {
        return false;
    }
    *used += 1;
    true
}

impl JoinGate {
    fn window(&self, now: Instant) -> std::sync::MutexGuard<'_, Window> {
        let mut window = self.window.lock().expect("join window");
        if now.saturating_duration_since(window.started) >= JOIN_WINDOW {
            window.started = now;
            window.addresses.clear();
            window.targets.clear();
        }
        window
    }

    /// Counted per client address, so reconnecting or changing device keys gains nothing.
    pub(super) fn admit_address(&self, ip: IpAddr, now: Instant) -> bool {
        count(
            &mut self.window(now).addresses,
            net::client_address(ip),
            JOIN_OPENS_PER_ADDRESS,
        )
    }

    /// Budgets for the joiner's and the entry's side of one new stream.
    pub(super) fn open(
        &self,
        target: &str,
        now: Instant,
    ) -> std::result::Result<(JoinBudget, JoinBudget), &'static [u8]> {
        let slot = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| &b"join_busy"[..])?;
        if !count(
            &mut self.window(now).targets,
            target.to_owned(),
            JOIN_OPENS_PER_TARGET,
        ) {
            return Err(b"join_limited");
        }
        Ok((
            JoinBudget {
                remaining: MAX_JOIN_REQUEST_BYTES,
                _slot: Some(slot),
            },
            JoinBudget {
                remaining: MAX_JOIN_REPLY_BYTES,
                _slot: None,
            },
        ))
    }
}

/// Ends both sides of a join stream its two ends left open.
pub(super) fn expire(
    source: &Arc<AttachedPeer>,
    source_stream: u32,
    target: &Arc<AttachedPeer>,
    target_stream: u32,
) {
    let (source, target) = (Arc::downgrade(source), Arc::downgrade(target));
    tokio::spawn(async move {
        tokio::time::sleep(JOIN_STREAM_LIFETIME + Duration::from_secs(5)).await;
        let Some(target) = target.upgrade() else {
            return;
        };
        // The target's ID is never reused, unlike the one the source chose.
        if target
            .streams
            .lock()
            .expect("streams")
            .remove(&target_stream)
            .is_none()
        {
            return;
        }
        let _ = target
            .tx
            .try_send(encode_frame(KIND_CLOSE, target_stream, b"join_timeout").unwrap_or_default());
        if let Some(source) = source.upgrade() {
            let mut streams = source.streams.lock().expect("streams");
            if matches!(streams.get(&source_stream), Some(HubRoute::Peer { peer, peer_stream_id, .. })
                if *peer_stream_id == target_stream && peer.as_ptr() == Arc::as_ptr(&target))
            {
                streams.remove(&source_stream);
                let _ = source.tx.try_send(
                    encode_frame(KIND_CLOSE, source_stream, b"join_timeout").unwrap_or_default(),
                );
            }
        }
    });
}

/// A gateway attach that lasts only as long as the join of a Node that is not running.
pub(crate) struct JoinAttach(#[allow(dead_code)] AbortOnDrop);

impl GatewayClient {
    /// Attaches `node` for the length of one join.
    pub(crate) fn attach_for_join(
        self: &Arc<Self>,
        node: Arc<Runtime>,
        origin: String,
    ) -> JoinAttach {
        let client = self.clone();
        JoinAttach(AbortOnDrop(tokio::spawn(client.run_loop(node, origin))))
    }

    /// Waits up to `within` for the attach to come up.
    pub(crate) async fn wait_connected(&self, within: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + within;
        while !self.is_connected() {
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::LocalIdentity;

    fn peer(conn_id: u64) -> (Arc<AttachedPeer>, mpsc::Receiver<Vec<u8>>) {
        let (tx, rx) = mpsc::channel(1024);
        let (stop, _) = oneshot::channel();
        (
            Arc::new(AttachedPeer::new(
                conn_id,
                tx,
                stop,
                IpAddr::from([192, 0, 2, conn_id as u8]),
            )),
            rx,
        )
    }

    fn last_close(rx: &mut mpsc::Receiver<Vec<u8>>) -> Option<Vec<u8>> {
        let mut close = None;
        while let Ok(frame) = rx.try_recv() {
            let (kind, _, payload) = decode_frame(&frame).unwrap();
            if kind == KIND_CLOSE {
                close = Some(payload.to_vec());
            }
        }
        close
    }

    #[test]
    fn join_rates_hold_across_keys_and_reset_with_the_window() {
        let gate = JoinGate::default();
        let now = Instant::now();
        let ip: IpAddr = "2001:db8::1".parse().unwrap();
        for _ in 0..JOIN_OPENS_PER_ADDRESS {
            assert!(gate.admit_address(ip, now));
        }
        assert!(!gate.admit_address("2001:db8::2".parse().unwrap(), now));
        assert!(gate.admit_address("192.0.2.1".parse().unwrap(), now));
        assert!(gate.admit_address(ip, now + JOIN_WINDOW));

        let later = now + JOIN_WINDOW;
        for _ in 0..JOIN_OPENS_PER_TARGET {
            assert!(gate.open("target", later).is_ok());
        }
        assert_eq!(gate.open("target", later).err(), Some(&b"join_limited"[..]));
        let held: Vec<_> = (0..MAX_GATEWAY_JOIN_STREAMS)
            .map(|n| gate.open(&n.to_string(), later).unwrap())
            .collect();
        assert_eq!(gate.open("other", later).err(), Some(&b"join_busy"[..]));
        drop(held);
        assert!(gate.open("other", later).is_ok());
    }

    #[tokio::test]
    async fn gateway_bounds_join_streams_without_touching_member_streams() -> Result<()> {
        let hub = GatewayHub::default();
        let (a, b) = (
            LocalIdentity::generate().device_id()?,
            LocalIdentity::generate().device_id()?,
        );
        let ((source, mut from_hub), (target, mut to_target)) = (peer(1), peer(2));
        hub.attached
            .write()
            .unwrap()
            .extend([(a.clone(), source.clone()), (b.clone(), target.clone())]);
        let open = |id: u32, alpn: &[u8]| {
            hub.handle_peer_frame(
                &a,
                &source,
                &encode_frame(KIND_OPEN_PEER, id, &encode_open_peer(&b, alpn)?)?,
            )
        };
        let send = |from: &Arc<AttachedPeer>, id: u32, len: usize| {
            hub.handle_peer_frame(&a, from, &encode_frame(KIND_DATA, id, &vec![0; len])?)
        };

        for n in 1..=MAX_JOIN_STREAMS_PER_NODE as u32 {
            open(n * 2, net::JOIN)?;
        }
        assert_eq!(last_close(&mut from_hub), None);
        open(100, net::JOIN)?;
        assert_eq!(
            last_close(&mut from_hub).as_deref(),
            Some(&b"join_busy"[..])
        );
        open(102, net::SYNC)?;
        assert_eq!(last_close(&mut from_hub), None);
        send(&source, 102, MAX_JOIN_REQUEST_BYTES + 1)?;
        assert_eq!(last_close(&mut from_hub), None);
        last_close(&mut to_target);

        send(&source, 2, MAX_JOIN_REQUEST_BYTES)?;
        send(&source, 2, 1)?;
        assert_eq!(
            last_close(&mut from_hub).as_deref(),
            Some(&b"join_too_large"[..])
        );
        assert_eq!(
            last_close(&mut to_target).as_deref(),
            Some(&b"join_too_large"[..])
        );
        send(&target, 3, MAX_JOIN_REPLY_BYTES + 1)?;
        assert_eq!(
            last_close(&mut from_hub).as_deref(),
            Some(&b"join_too_large"[..])
        );
        assert_eq!(
            hub.joins.slots.available_permits(),
            MAX_GATEWAY_JOIN_STREAMS - MAX_JOIN_STREAMS_PER_NODE + 2
        );
        Ok(())
    }
}
