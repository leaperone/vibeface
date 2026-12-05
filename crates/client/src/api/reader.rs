use super::*;
use crate::replay::ReplayState;
use anyhow::bail;

/// Authenticated reads and event subscriptions without a durable writer lease.
#[derive(Clone)]
pub struct ClientReader {
    key: Arc<ClientKey>,
    connection: Connection,
    target: String,
    network: String,
    generation: String,
    events: broadcast::Sender<ClientEvent>,
    initial_events: Arc<Mutex<Option<broadcast::Receiver<ClientEvent>>>>,
    active: Arc<AtomicBool>,
    replay: Arc<ReplayState>,
}
impl ClientReader {
    pub async fn open(key: Arc<ClientKey>, endpoint: Endpoint) -> Result<Self> {
        let session = Client::authenticate(&key, &endpoint).await?;
        let network = session.proof.network_id;
        let connection = session.connection;
        let replay = Arc::new(ReplayState::default());
        let (events, receiver) = broadcast::channel(128);
        let attempt = replay.reserve();
        let (events, generation, attempt, replay_kind, answer) =
            subscribe_connection(&connection, &network, replay.clone(), events, attempt).await?;
        ensure!(
            replay.commit(&attempt, replay_kind, &answer),
            "connection attempt was superseded"
        );
        Ok(Self {
            key,
            connection,
            target: endpoint.node_id().to_owned(),
            network,
            generation,
            events,
            active: Arc::new(AtomicBool::new(true)),
            initial_events: Arc::new(Mutex::new(Some(receiver))),
            replay,
        })
    }
    pub async fn read(&self, request: ReadRequest) -> Result<Value> {
        ensure!(
            self.active.load(Ordering::Acquire),
            "reader generation is closed"
        );
        read_connection(&self.connection, request).await
    }
    pub fn subscribe(&self) -> broadcast::Receiver<ClientEvent> {
        let receiver = self
            .initial_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .unwrap_or_else(|| self.events.subscribe());
        if self.replay.take_resync() {
            let events = self.events.clone();
            let generation = self.generation.clone();
            let network = self.network.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                let _ = events.send(ClientEvent {
                    generation,
                    network_id: network,
                    payload: json!({"type":"resync_required"}),
                });
            });
        }
        receiver
    }
    pub async fn reconnect(&self, endpoint: Endpoint) -> Result<Self> {
        let session = Client::authenticate(&self.key, &endpoint).await?;
        let next_network = session.proof.network_id.clone();
        let replay = if next_network == self.network {
            self.replay.clone()
        } else {
            Arc::new(ReplayState::default())
        };
        let (events, receiver) = broadcast::channel(128);
        let attempt = replay.reserve();
        let (events, generation, attempt, replay_kind, answer) = subscribe_connection(
            &session.connection,
            &next_network,
            replay.clone(),
            events,
            attempt,
        )
        .await?;
        if !replay.commit(&attempt, replay_kind, &answer) {
            session.connection.close();
            bail!("connection attempt was superseded");
        }
        let next = Self {
            key: self.key.clone(),
            connection: session.connection,
            target: endpoint.node_id().to_owned(),
            network: next_network,
            generation,
            events,
            active: Arc::new(AtomicBool::new(true)),
            initial_events: Arc::new(Mutex::new(Some(receiver))),
            replay,
        };
        self.close();
        Ok(next)
    }
    pub fn close(&self) {
        self.active.store(false, Ordering::Release);
        self.connection.close();
    }
    pub fn network_id(&self) -> &str {
        &self.network
    }
    pub fn target_node(&self) -> &str {
        &self.target
    }
    pub fn generation(&self) -> &str {
        &self.generation
    }
    pub fn client_id(&self) -> &str {
        self.key.device_id()
    }
}
