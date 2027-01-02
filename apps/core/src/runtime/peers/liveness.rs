//! How soon a stopped member Node is shown offline. This only informs display and routing
//! hints; it never decides whether a write may be sent.
use super::*;

const LIVENESS_INTERVAL: Duration = Duration::from_secs(15);
const LIVENESS_TIMEOUT: Duration = Duration::from_secs(5);
const SYNC_FRESHNESS_MS: i64 = 120_000;

impl PeerSync {
    pub(crate) fn recently_synced(&self, now: i64) -> bool {
        !self.unreachable
            && self
                .last_synced_at_ms
                .is_some_and(|ts| now.saturating_sub(ts) <= SYNC_FRESHNESS_MS)
    }

    /// A cached connection outlives a killed peer until QUIC times it out, so a failed
    /// exchange outweighs it.
    pub(crate) fn online(&self, linked: bool, now: i64) -> bool {
        !self.unreachable && (linked || self.recently_synced(now))
    }
}

impl Runtime {
    /// Records whether the latest exchange reached `peer` and tells clients when that changes.
    /// A peer that is back is synced now instead of at the next round.
    pub(crate) fn note_peer_reachability(&self, network: &str, peer: &str, reachable: bool) {
        {
            let mut peers = self.sync_peers.lock().expect("sync peers");
            let state = peers.entry(peer.to_owned()).or_default();
            if state.unreachable != reachable {
                return;
            }
            state.unreachable = !reachable;
        }
        if reachable {
            self.wake_sync(peer);
        }
        self.publish_reread(network);
    }

    /// Every answer that can show a peer online passes here, so connections left from an
    /// earlier run of that peer are gone first.
    pub(crate) fn note_peer_answer(
        &self,
        network: &str,
        peer: &str,
        answer: &Result<(Value, Option<Connection>)>,
    ) {
        if let Ok((reply, connection)) = answer {
            self.note_boot(peer, reply, connection.as_ref());
        }
        self.note_peer_reachability(network, peer, answer.is_ok());
    }

    /// Checks a peer as soon as its connection closes, so a stopped Node is not shown online
    /// until the next sync round.
    pub(super) fn watch_peer_link(
        self: &Arc<Self>,
        network: &str,
        peer: &str,
        connection: Connection,
    ) {
        let id = connection.stable_id();
        {
            let mut peers = self.sync_peers.lock().expect("sync peers");
            let state = peers.entry(peer.to_owned()).or_default();
            if state.watched_link == Some(id) {
                return;
            }
            state.watched_link = Some(id);
        }
        let (node, network, peer) = (self.clone(), network.to_owned(), peer.to_owned());
        let _ = self.spawn_background(async move {
            connection.closed().await;
            node.probe_peer(&network, &peer).await;
        });
    }

    pub(super) async fn probe_peer(self: &Arc<Self>, network: &str, peer: &str) {
        let Ok(hello) = self.hello(network).await else {
            return;
        };
        let answer = tokio::time::timeout(
            LIVENESS_TIMEOUT,
            self.peer_transport_request(
                peer,
                net::SYNC,
                &hello,
                LIVENESS_TIMEOUT,
                std::convert::identity,
            ),
        )
        .await;
        let answer = answer.unwrap_or_else(|elapsed| Err(elapsed.into()));
        self.note_peer_answer(network, peer, &answer);
        if let Ok((_, Some(connection))) = answer {
            self.watch_peer_link(network, peer, connection);
        }
    }

    /// Covers peers reached without a connection of their own, such as through a gateway.
    pub(super) async fn run_liveness_loop(self: Arc<Self>) {
        let mut tick = tokio::time::interval(LIVENESS_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        loop {
            tick.tick().await;
            let Ok((network, peers)) = self.member_peers().await else {
                continue;
            };
            let now = now_ms();
            let due: Vec<String> = {
                let states = self.sync_peers.lock().expect("sync peers");
                peers
                    .into_iter()
                    .filter(|peer| states.get(peer).is_some_and(|s| s.recently_synced(now)))
                    .collect()
            };
            futures_util::future::join_all(due.iter().map(|peer| self.probe_peer(&network, peer)))
                .await;
        }
    }
}
