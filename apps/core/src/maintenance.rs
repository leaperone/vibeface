#![allow(clippy::disallowed_methods)] // TODO: migrate remaining Mutex::lock call sites to vibeface_protocol::lock

use crate::runtime::Runtime;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Notify,
};
use vibeface_bridge::platform::{
    ipc::{Endpoint, Listener, Stream},
    privatefs,
};
use zeroize::Zeroizing;

use vibeface_control::maintenance::{
    MAX_PACKET, MaintenanceResponse, MaintenanceStatus as Status, PROTOCOL, REQUEST_TIMEOUT,
};
const SOCKET_NAME: &str = "maintenance.sock";
/// Names the maintenance endpoint in the message a person reads.
const LABEL: &str = "the maintenance socket";

#[derive(Debug)]
pub struct Busy(pub String);
impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "node is busy: {}", self.0)
    }
}
impl std::error::Error for Busy {}

/// The Node answered and turned the request down; sending it again gets the same answer.
#[derive(Debug)]
pub struct Refused(pub String);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Refused {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Open,
    Maintenance,
    PendingActivation,
}
struct State {
    mode: Mode,
    active: usize,
}
pub struct Gate {
    state: Mutex<State>,
    changed: Notify,
}
#[must_use]
pub struct WorkGuard(Arc<Gate>);
struct MaintenanceGuard {
    gate: Arc<Gate>,
    pending: Option<PathBuf>,
}

impl Gate {
    pub fn new(pending_activation: bool) -> Self {
        Self {
            state: Mutex::new(State {
                mode: if pending_activation {
                    Mode::PendingActivation
                } else {
                    Mode::Open
                },
                active: 0,
            }),
            changed: Notify::new(),
        }
    }
    pub fn enter(self: &Arc<Self>) -> Result<WorkGuard> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.mode != Mode::Open {
            return Err(Busy("maintenance is in progress; retry after the update".into()).into());
        }
        state.active = state
            .active
            .checked_add(1)
            .context("too many active operations")?;
        Ok(WorkGuard(self.clone()))
    }
    pub async fn enter_when_open(self: &Arc<Self>) -> WorkGuard {
        loop {
            let changed = self.changed.notified();
            if let Ok(guard) = self.enter() {
                return guard;
            }
            changed.await;
        }
    }
    fn acquire(self: &Arc<Self>, pending: Option<PathBuf>) -> Result<MaintenanceGuard> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.mode != Mode::Open || state.active != 0 {
            return Err(Busy("active work or another maintenance request".into()).into());
        }
        state.mode = Mode::Maintenance;
        Ok(MaintenanceGuard {
            gate: self.clone(),
            pending,
        })
    }
    fn commit(&self, pending: &Path) -> Result<()> {
        self.commit_with_sync(pending, privatefs::sync_dir)
    }
    fn commit_with_sync(
        &self,
        pending: &Path,
        sync: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        ensure!(
            state.mode != Mode::Maintenance,
            "another maintenance lease is active"
        );
        let synced = match std::fs::symlink_metadata(pending) {
            Ok(metadata) => {
                ensure!(
                    metadata.is_file()
                        && !metadata.file_type().is_symlink()
                        && metadata.len() <= 65536,
                    "invalid update activation journal"
                );
                let journal: serde_json::Value = serde_json::from_slice(&std::fs::read(pending)?)?;
                ensure!(
                    journal["phase"] == "confirmed",
                    "update activation has not been confirmed"
                );
                std::fs::remove_file(pending)?;
                sync(pending.parent().context("update journal has no parent")?)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => return Err(error.into()),
        };
        state.mode = Mode::Open;
        self.changed.notify_waiters();
        synced
    }
}
impl Drop for WorkGuard {
    fn drop(&mut self) {
        self.0
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active -= 1;
    }
}
impl Drop for MaintenanceGuard {
    fn drop(&mut self) {
        let pending = self
            .pending
            .as_ref()
            .is_some_and(|path| path.try_exists().unwrap_or(true));
        self.gate
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mode = if pending {
            Mode::PendingActivation
        } else {
            Mode::Open
        };
        self.gate.changed.notify_waiters();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Health {
    pub device_id: String,
    pub version: String,
    pub web_enabled: bool,
    pub http_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_state: Option<crate::store::WriteState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<PeerHealth>,
    /// Present while the mesh runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh: Option<MeshHealth>,
    /// Present while the Node's network runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkHealth>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkHealth {
    pub home_relays: Vec<crate::net::HomeRelay>,
    /// The latest network change since this Node started.
    pub last_change: Option<crate::net::NetworkChange>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeshHealth {
    /// Records that have not expired, this Node's own included.
    pub records: usize,
    pub neighbors: usize,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerHealth {
    pub device_id: String,
    pub path: Option<crate::net::PathKind>,
    pub name: String,
    /// `None` until the first sync attempt with this peer finishes.
    pub reachable: Option<bool>,
    pub synced_ms: Option<i64>,
    /// Round-trip time of the selected path while a dialed connection is open.
    pub rtt_ms: Option<u32>,
    /// Switches between direct and relay since this Node started.
    pub path_changes: u32,
    /// Dialed connections that closed without this Node closing them, since it started.
    pub disconnects: u32,
    /// Connections dialed again after the first, since this Node started.
    pub redials: u32,
    /// Why the latest sync attempt failed, while it is failing.
    pub last_error: Option<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Command {
    Acquire,
    Probe,
    Commit,
    /// Turn local browser access without confirmation on or off.
    LocalAccess(bool),
    /// Start this Node's join with an invite link, or read how far the same join got.
    Join {
        link: String,
        name: String,
    },
    DeliveryWallet(vibeface_control::maintenance::WalletCommand),
    DeliveryConfig(Box<crate::delivery::DeliveryConfig>),
    DeliveryBudget(Box<crate::delivery::budget::BudgetCommand>),
    DeliveryKeyOperation {
        action: crate::delivery::KeyAction,
        intent_id: String,
        gas_cap: String,
    },
    /// Edit the mesh bootstrap nodes in config.json and the running mesh.
    MeshBootstrap {
        add: Vec<String>,
        remove: Vec<String>,
    },
    /// Set one config.json value; the running Node applies it when it restarts.
    ConfigSet {
        key: String,
        value: serde_json::Value,
    },
    /// Call a client method as the owner at this computer, with what a local page may do.
    Client {
        method: String,
        params: serde_json::Value,
    },
    /// The health checks' open problems and the last hour's warnings and errors.
    Health,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    protocol: u32,
    command: Command,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    protocol: u32,
    status: Status,
    health: Option<Health>,
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wallet: Option<crate::delivery::wallet::WalletStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delivery: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    join: Option<crate::client::NodeJoin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<serde_json::Value>,
}

async fn read_packet<T: for<'de> Deserialize<'de>>(stream: &mut Stream) -> Result<T> {
    tokio::time::timeout(REQUEST_TIMEOUT, async {
        let mut packet = Zeroizing::new(Vec::new());
        let mut chunk = Zeroizing::new([0u8; 8192]);
        loop {
            let count = stream.read(&mut chunk[..]).await?;
            ensure!(count != 0, "maintenance socket closed before response");
            let start = packet.len();
            packet.extend_from_slice(&chunk[..count]);
            ensure!(
                packet.len() <= MAX_PACKET,
                "maintenance packet is too large"
            );
            if let Some(end) = chunk[..count]
                .iter()
                .position(|byte| *byte == b'\n')
                .map(|at| start + at)
            {
                ensure!(
                    end + 1 == packet.len(),
                    "unexpected maintenance packet data"
                );
                return serde_json::from_slice(&packet[..end])
                    .context("invalid maintenance packet");
            }
        }
    })
    .await
    .context("maintenance socket timed out")?
}
async fn write_packet<T: Serialize>(stream: &mut Stream, value: &T) -> Result<()> {
    let mut bytes = Zeroizing::new(serde_json::to_vec(value)?);
    bytes.push(b'\n');
    tokio::time::timeout(REQUEST_TIMEOUT, stream.write_all(&bytes))
        .await
        .context("maintenance socket timed out")??;
    Ok(())
}
/// The maintenance endpoint of the Node whose data directory this is.
fn endpoint_parts(data_dir: &Path) -> Result<(PathBuf, Endpoint)> {
    let device_id = crate::config::identity(data_dir)?.device_id()?;
    let socket_dir = vibeface_bridge::platform::ipc::runtime_dir(&device_id[..32])?;
    let endpoint = Endpoint::in_private_dir(&socket_dir, SOCKET_NAME)?;
    Ok((socket_dir, endpoint))
}

fn endpoint(data_dir: &Path) -> Result<Endpoint> {
    Ok(endpoint_parts(data_dir)?.1)
}

/// Creates and locks down the endpoint directory only when this Node is starting its listener.
fn listener_endpoint(data_dir: &Path) -> Result<Endpoint> {
    let (socket_dir, endpoint) = endpoint_parts(data_dir)?;
    match privatefs::create_dir(&socket_dir) {
        Ok(()) => {}
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::AlreadyExists) => {}
        Err(error) => return Err(error),
    }
    let metadata = std::fs::symlink_metadata(&socket_dir)?;
    ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "the private maintenance socket directory must not be a link"
    );
    ensure!(
        privatefs::same_owner(&socket_dir, data_dir)?,
        "private maintenance socket directory has unexpected ownership"
    );
    privatefs::restrict_dir(&socket_dir)?;
    Ok(endpoint)
}

/// Where the CLI reaches this Node's maintenance endpoint, as a person sees it.
pub fn socket_path(data_dir: &Path) -> Result<PathBuf> {
    Ok(endpoint(data_dir)?.path().to_owned())
}

async fn request(data_dir: &Path, command: Command) -> Result<(Stream, Response)> {
    let endpoint = endpoint(data_dir)?;
    endpoint.ensure_private(LABEL)?;
    let mut stream = tokio::time::timeout(REQUEST_TIMEOUT, Stream::connect(&endpoint))
        .await
        .context("maintenance connection timed out")??;
    stream.require_current_account(LABEL)?;
    write_packet(
        &mut stream,
        &Request {
            protocol: PROTOCOL,
            command,
        },
    )
    .await?;
    let response: Response = read_packet(&mut stream).await?;
    ensure!(
        response.protocol == PROTOCOL,
        "unsupported maintenance protocol"
    );
    match response.status {
        Status::Busy => {
            let error = response.error.unwrap_or_else(|| "active work".into());
            return Err(Busy(error.trim_start_matches("node is busy: ").to_owned()).into());
        }
        Status::Error => {
            return Err(Refused(
                response
                    .error
                    .unwrap_or_else(|| "maintenance request failed".into()),
            )
            .into());
        }
        _ => {}
    }
    Ok((stream, response))
}
pub async fn probe(data_dir: &Path) -> Result<Health> {
    let (_, response) = request(data_dir, Command::Probe).await?;
    ensure!(
        response.status == Status::Healthy,
        "node did not report healthy"
    );
    response
        .health
        .context("maintenance response has no identity")
}
/// Applies the setting in the running Node; only this user can reach the socket.
pub async fn set_local_access(data_dir: &Path, enabled: bool) -> Result<()> {
    let (_, response) = request(data_dir, Command::LocalAccess(enabled)).await?;
    ensure!(
        response.status == Status::Healthy,
        "node did not apply local browser access"
    );
    Ok(())
}

/// Hands `vibeface join` to the running Node. The same link again only reads the join's state,
/// so a request whose reply was lost is safe to send again.
pub async fn join(data_dir: &Path, link: &str, name: &str) -> Result<crate::client::NodeJoin> {
    let (_, response) = request(
        data_dir,
        Command::Join {
            link: link.to_owned(),
            name: name.to_owned(),
        },
    )
    .await?;
    ensure!(
        response.status == Status::Healthy,
        "node did not report healthy"
    );
    response.join.context("node did not report its join")
}

/// Hands `vibeface mesh bootstrap` to the running Node, which saves the list and joins through it.
pub async fn mesh_bootstrap(data_dir: &Path, add: Vec<String>, remove: Vec<String>) -> Result<()> {
    let (_, response) = request(data_dir, Command::MeshBootstrap { add, remove }).await?;
    ensure!(
        response.status == Status::Healthy,
        "node did not apply the bootstrap nodes"
    );
    Ok(())
}

/// Set one config.json value in the running Node; see `crate::config::Config::set`.
pub async fn config_set(data_dir: &Path, key: &str, value: serde_json::Value) -> Result<()> {
    let (_, response) = request(
        data_dir,
        Command::ConfigSet {
            key: key.to_owned(),
            value,
        },
    )
    .await?;
    ensure!(
        response.status == Status::Healthy,
        "node did not apply configuration"
    );
    Ok(())
}

pub async fn serve(runtime: Arc<Runtime>, data_dir: PathBuf) -> Result<()> {
    let mut listener = Listener::claim(&listener_endpoint(&data_dir)?).await?;
    loop {
        let stream = listener.accept().await?;
        let node = runtime.clone();
        let pending = data_dir.join("update-pending.json");
        runtime.spawn_background(async move {
            if let Err(error) = connection(node, pending, stream).await {
                tracing::debug!(%error, "maintenance connection ended");
            }
        })?;
    }
}

async fn write_response(stream: &mut Stream, response: &Response) -> Result<()> {
    let health = serde_json::from_value(serde_json::to_value(
        response
            .health
            .as_ref()
            .context("maintenance response has no health")?,
    )?)
    .context("maintenance response has malformed health")?;
    let wire = match response.status {
        Status::Ready => MaintenanceResponse::LeaseGranted(health),
        Status::Committed => MaintenanceResponse::Committed(health),
        Status::Busy => MaintenanceResponse::Busy {
            health,
            error: response
                .error
                .clone()
                .unwrap_or_else(|| "active work".into()),
        },
        Status::Error => MaintenanceResponse::Refused {
            health,
            error: response
                .error
                .clone()
                .unwrap_or_else(|| "maintenance request failed".into()),
        },
        Status::Healthy => {
            if let Some(wallet) = response.wallet.as_ref() {
                MaintenanceResponse::Wallet {
                    health,
                    wallet: serde_json::from_value(serde_json::to_value(wallet)?)
                        .context("maintenance response has malformed wallet")?,
                }
            } else if let Some(delivery) = response.delivery.as_ref() {
                MaintenanceResponse::Delivery {
                    health,
                    delivery: delivery.clone(),
                }
            } else if let Some(join) = response.join.as_ref() {
                MaintenanceResponse::Join {
                    health,
                    join: serde_json::from_value(serde_json::to_value(join)?)
                        .context("maintenance response has malformed join")?,
                }
            } else if let Some(result) = response.result.as_ref() {
                MaintenanceResponse::ClientResult {
                    health,
                    result: result.clone(),
                }
            } else {
                MaintenanceResponse::Applied(health)
            }
        }
    };
    write_packet(stream, &wire).await
}

async fn connection(runtime: Arc<Runtime>, pending: PathBuf, mut stream: Stream) -> Result<()> {
    stream.require_current_account(LABEL)?;
    ensure!(
        privatefs::owner_of(&runtime.data_dir)? == privatefs::current_account()?,
        "the maintenance socket requires the owner of the data directory"
    );
    let request: Request = read_packet(&mut stream).await?;
    ensure!(
        request.protocol == PROTOCOL,
        "unsupported maintenance protocol"
    );
    let write_state = *runtime.write_state.borrow();
    let health = Health {
        device_id: runtime.identity.device_id()?,
        version: env!("CARGO_PKG_VERSION").into(),
        web_enabled: runtime.config.web_enabled,
        http_enabled: runtime.config.web_enabled,
        write_state: Some(write_state),
        peers: runtime.peer_health().await,
        mesh: runtime.net().ok().and_then(|net| net.mesh()).map(|mesh| {
            let (records, neighbors) = mesh.counts();
            MeshHealth { records, neighbors }
        }),
        network: runtime.network_health(),
    };
    let mut response = Response {
        protocol: PROTOCOL,
        status: Status::Healthy,
        health: Some(health),
        error: None,
        wallet: None,
        delivery: None,
        join: None,
        result: None,
    };
    match request.command {
        Command::Probe => write_response(&mut stream, &response).await?,
        Command::DeliveryWallet(command) => {
            let result = match runtime.maintenance.enter() {
                Ok(_guard) => runtime.delivery.local_wallet(command).await,
                Err(error) => Err(error),
            };
            match result {
                Ok(status) => response.wallet = Some(status),
                Err(error) => {
                    response.status = Status::Error;
                    response.error = Some(error.to_string());
                }
            }
            write_response(&mut stream, &response).await?;
        }
        Command::DeliveryBudget(command) => {
            let result = match runtime.maintenance.enter() {
                Ok(_guard) => runtime.delivery.local_budget(*command).await,
                Err(error) => Err(error),
            };
            match result {
                Ok(value) => response.delivery = Some(value),
                Err(error) => {
                    response.status = Status::Error;
                    response.error = Some(error.to_string());
                }
            }
            write_response(&mut stream, &response).await?;
        }
        Command::DeliveryConfig(config) => {
            let result = match runtime.maintenance.enter() {
                Ok(_guard) => runtime.delivery.configure_local(*config),
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                response.status = Status::Error;
                response.error = Some(error.to_string());
            }
            write_response(&mut stream, &response).await?;
        }
        Command::DeliveryKeyOperation {
            action,
            intent_id,
            gas_cap,
        } => {
            let diagnostics = if matches!(action, crate::delivery::KeyAction::Register) {
                crate::delivery::proof::Diagnostics::open(&runtime.data_dir, &intent_id)
            } else {
                None
            };
            let mut owner = crate::delivery::proof::DiagnosticStage::new(
                diagnostics.as_ref(),
                "owner_guard",
                "key",
            );
            let admission = runtime.maintenance.enter();
            if admission.is_ok() {
                owner.ok();
            }
            drop(owner);
            let result = match admission {
                Ok(_guard) => {
                    runtime
                        .delivery
                        .local_key_operation(action, &intent_id, &gas_cap, diagnostics.as_ref())
                        .await
                }
                Err(error) => Err(error),
            };
            let mut completion = crate::delivery::proof::DiagnosticStage::new(
                diagnostics.as_ref(),
                "owner_response",
                "key",
            );
            if result.is_ok() {
                completion.ok();
            }
            drop(completion);
            match result {
                Ok(value) => response.delivery = Some(value),
                Err(error) => {
                    response.status = Status::Error;
                    response.error = Some(error.to_string());
                }
            }
            write_response(&mut stream, &response).await?;
        }
        Command::Join { link, name } => {
            let link = Zeroizing::new(link);
            let result = match runtime.maintenance.enter() {
                Ok(_guard) => {
                    crate::client::start_node_join(
                        &runtime,
                        &link,
                        &name,
                        crate::client::JoinOwner::Terminal,
                    )
                    .await
                }
                Err(error) => Err(error),
            };
            match result {
                Ok(status) => response.join = Some(status),
                Err(error) => {
                    response.status = if error.downcast_ref::<Busy>().is_some() {
                        Status::Busy
                    } else {
                        Status::Error
                    };
                    response.error = Some(error.to_string());
                }
            }
            write_response(&mut stream, &response).await?;
        }
        Command::MeshBootstrap { add, remove } => {
            if let Err(error) = runtime.edit_mesh_bootstrap(&add, &remove).await {
                response.status = Status::Error;
                response.error = Some(error.to_string());
            }
            write_response(&mut stream, &response).await?;
        }
        Command::ConfigSet { key, value } => {
            let result = {
                let _save = runtime.config_save.lock().await;
                crate::config::Config::set(&runtime.data_dir, &key, value)
            };
            if let Err(error) = result {
                response.status = Status::Error;
                response.error = Some(error.to_string());
            }
            write_response(&mut stream, &response).await?;
        }
        Command::Client { method, params } => {
            match crate::client::operator_wire_call(&runtime, &method, params).await {
                Ok(result) => response.result = Some(result),
                Err(error) => {
                    response.status = if error.downcast_ref::<Busy>().is_some() {
                        Status::Busy
                    } else {
                        Status::Error
                    };
                    response.error = Some(crate::logging::scrub(&error.to_string()));
                }
            }
            write_response(&mut stream, &response).await?;
        }
        Command::Health => {
            response.result = Some(runtime.health_status().await);
            write_response(&mut stream, &response).await?;
        }
        Command::LocalAccess(enabled) => {
            let result = {
                let _save = runtime.config_save.lock().await;
                runtime.local_access.set_enabled(enabled)
            };
            if let Err(error) = result {
                response.status = Status::Error;
                response.error = Some(error.to_string());
            }
            write_response(&mut stream, &response).await?;
        }
        Command::Commit => {
            let result = runtime.maintenance.commit(&pending);
            response.status = if result.is_ok() {
                Status::Committed
            } else {
                Status::Error
            };
            response.error = result.err().map(|error| error.to_string());
            write_response(&mut stream, &response).await?;
        }
        Command::Acquire => {
            let lease = match runtime.maintenance.acquire(Some(pending)) {
                Ok(lease) => {
                    if let Err(error) = runtime.maintenance_idle().await {
                        drop(lease);
                        response.status = if error.downcast_ref::<Busy>().is_some() {
                            Status::Busy
                        } else {
                            Status::Error
                        };
                        response.error = Some(error.to_string());
                        write_response(&mut stream, &response).await?;
                        return Ok(());
                    }
                    lease
                }
                Err(error) => {
                    response.status = Status::Busy;
                    response.error = Some(error.to_string());
                    write_response(&mut stream, &response).await?;
                    return Ok(());
                }
            };
            response.status = Status::Ready;
            write_response(&mut stream, &response).await?;
            let mut byte = [0];
            let _ = stream.read(&mut byte).await;
            drop(lease);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{self, Config},
        crypto::LocalIdentity,
    };
    use anyhow::bail;
    use std::time::Duration;
    use vibeface_control::maintenance::{self as maintenance_client, MaintenanceCommand};

    #[tokio::test]
    async fn inspecting_a_stopped_node_does_not_create_or_restrict_its_endpoint_directory()
    -> Result<()> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!(
                "maintenance-inspect-stopped-{}",
                uuid::Uuid::new_v4()
            ));
        config::private_dir(&dir)?;
        let dir = dir.canonicalize()?;
        config::private_write(&dir.join("data-epoch.json"), &config::data_epoch_marker())?;
        let node_identity = LocalIdentity::generate();
        let data = Config::local("127.0.0.1:4790".parse()?, vec![dir.clone()], false);
        data.save(&dir)?;
        config::private_write(
            &dir.join("identity.json"),
            &serde_json::to_vec(&node_identity)?,
        )?;

        let runtime_dir =
            vibeface_bridge::platform::ipc::runtime_dir(&node_identity.device_id()?[..32])?;
        assert!(
            !runtime_dir.exists(),
            "the controlled fixture endpoint must start absent"
        );
        #[cfg(unix)]
        let permissions = {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::metadata(&dir)?.permissions().mode()
        };
        #[cfg(windows)]
        let permissions = privatefs::is_private(&dir)?;

        let inspected = crate::control::inspect(&dir).await?;
        assert_eq!(
            inspected.status,
            vibeface_control::inspection::NodeStatus::Stopped
        );
        assert!(
            !runtime_dir.exists(),
            "read-only inspection must not create the endpoint directory"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(&dir)?.permissions().mode(), permissions);
        }
        #[cfg(windows)]
        assert_eq!(privatefs::is_private(&dir)?, permissions);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn listener_endpoint_secures_the_runtime_directory_not_the_abstract_endpoint_name() -> Result<()>
    {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!(
                "maintenance-listener-endpoint-{}",
                uuid::Uuid::new_v4()
            ));
        config::private_dir(&dir)?;
        let dir = dir.canonicalize()?;
        let node_identity = LocalIdentity::generate();
        config::private_write(
            &dir.join("identity.json"),
            &serde_json::to_vec(&node_identity)?,
        )?;
        let device_id = node_identity.device_id()?;
        let runtime_dir = vibeface_bridge::platform::ipc::runtime_dir(&device_id[..32])?;
        assert!(!runtime_dir.exists());

        let endpoint = listener_endpoint(&dir)?;
        assert!(runtime_dir.is_dir());
        assert!(privatefs::is_private(&runtime_dir)?);
        assert!(privatefs::same_owner(&runtime_dir, &dir)?);
        #[cfg(unix)]
        assert_eq!(endpoint.path(), &runtime_dir.join(SOCKET_NAME));
        #[cfg(windows)]
        {
            assert!(endpoint.path().to_string_lossy().starts_with(r"\\.\pipe\"));
            assert!(
                !endpoint.is_held(),
                "path preparation must not create a named pipe"
            );
            assert_ne!(endpoint.path().parent(), Some(runtime_dir.as_path()));
        }

        std::fs::remove_dir_all(runtime_dir)?;
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn shutdown_releases_a_maintenance_connection_with_its_client_still_open() -> Result<()> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("maintenance-shutdown-{}", uuid::Uuid::new_v4()));
        config::private_dir(&dir)?;
        let dir = dir.canonicalize()?;
        config::private_write(&dir.join("data-epoch.json"), &config::data_epoch_marker())?;
        let mut config = Config::local("127.0.0.1:4790".parse()?, vec![dir.clone()], false);
        config.providers.codex_app_server.socket = Some(dir.join("unavailable.sock"));
        config.save(&dir)?;
        config::private_write(
            &dir.join("identity.json"),
            &serde_json::to_vec(&LocalIdentity::generate())?,
        )?;
        let node = Arc::new(Runtime::open(&dir).await?);
        let retired = Arc::downgrade(&node);
        let server = tokio::spawn(serve(node.clone(), dir.clone()));
        let lease = async {
            tokio::time::timeout(Duration::from_secs(10), async {
                while probe(&dir).await.is_err() {
                    tokio::task::yield_now().await;
                }
            })
            .await?;
            maintenance_client::acquire(&socket_path(&dir)?).await
        }
        .await;
        server.abort();
        let _ = server.await;
        node.shutdown().await;
        node.shutdown().await;
        drop(node);
        assert!(
            retired.upgrade().is_none(),
            "shutdown releases the server even while the maintenance client is open"
        );
        let result = lease.map(drop);
        let device = config::identity(&dir)?.device_id()?;
        remove_dir_if_exists(&vibeface_bridge::platform::ipc::runtime_dir(&device[..32])?)?;
        std::fs::remove_dir_all(dir)?;
        result
    }

    fn remove_dir_if_exists(path: &Path) -> Result<()> {
        match std::fs::remove_dir_all(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    #[test]
    fn device_id_health_uses_only_the_current_field() -> Result<()> {
        let wire =
            r#"{"device_id":"device","version":"version","web_enabled":true,"http_enabled":true}"#;
        let health: Health = serde_json::from_str(wire)?;
        assert_eq!(health.device_id, "device");
        assert_eq!(serde_json::to_string(&health)?, wire);
        assert!(serde_json::from_str::<Health>(&wire.replace("device_id", "node_id")).is_err());
        Ok(())
    }

    #[test]
    fn confirmed_unlink_sync_failure_does_not_leave_unrecoverable_maintenance() -> Result<()> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("commit-sync-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let pending = dir.join("update-pending.json");
        crate::config::private_write(&pending, br#"{"phase":"confirmed"}"#)?;
        let gate = Arc::new(Gate::new(true));
        assert!(gate.enter().is_err());
        let result = gate.commit_with_sync(&pending, |_| bail!("injected directory sync failure"));
        assert!(result.is_err());
        assert!(!pending.exists());
        assert!(gate.enter().is_ok());
        gate.commit(&pending)?;
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn active_work_refuses_maintenance_and_nested_guards_are_safe() -> Result<()> {
        let gate = Arc::new(Gate::new(false));
        let first = gate.enter()?;
        let nested = gate.enter()?;
        assert!(gate.acquire(None).is_err());
        drop(first);
        assert!(gate.acquire(None).is_err());
        drop(nested);
        let lease = gate.acquire(None)?;
        assert!(gate.enter().is_err());
        drop(lease);
        assert!(gate.enter().is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn socket_lease_blocks_work_until_disconnect_and_pending_needs_commit() -> Result<()> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("maintenance-{}", uuid::Uuid::new_v4()));
        config::private_dir(&dir)?;
        let dir = dir.canonicalize()?;
        config::private_write(
            &dir.join("data-epoch.json"),
            &crate::config::data_epoch_marker(),
        )?;
        let mut config = Config::local("127.0.0.1:4790".parse()?, vec![dir.canonicalize()?], false);
        config.providers.codex_app_server.socket = Some(dir.join("unavailable.sock"));
        config.save(&dir)?;
        config::private_write(
            &dir.join("identity.json"),
            &serde_json::to_vec(&LocalIdentity::generate())?,
        )?;
        config::private_write(&dir.join("update-pending.json"), b"{}")?;
        let node = Arc::new(Runtime::open(&dir).await?);
        let server = tokio::spawn(serve(node.clone(), dir.clone()));
        let result = async {
            let health = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    if let Ok(health) = probe(&dir).await {
                        break health;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .context("the maintenance listener did not become ready")?;
            assert!(node.maintenance.enter().is_err());
            assert_eq!(health.device_id, node.identity.device_id()?);
            assert_eq!(health.version, env!("CARGO_PKG_VERSION"));
            for enabled in [false, true] {
                set_local_access(&dir, enabled).await?;
                assert_eq!(
                    node.local_access.enabled(),
                    enabled,
                    "the running Node applies it"
                );
                assert_eq!(
                    Config::load(&dir)?.local_auto_access,
                    enabled,
                    "and saves it"
                );
            }
            assert!(
                maintenance_client::request(&socket_path(&dir)?, MaintenanceCommand::Commit)
                    .await
                    .is_err()
            );
            config::private_write(
                &dir.join("update-pending.json"),
                br#"{"phase":"confirmed"}"#,
            )?;
            assert!(matches!(
                maintenance_client::request(&socket_path(&dir)?, MaintenanceCommand::Commit)
                    .await?,
                maintenance_client::MaintenanceResponse::Committed(_)
            ));
            assert!(!dir.join("update-pending.json").exists());
            let work = node.maintenance.enter()?;
            assert!(
                maintenance_client::acquire(&socket_path(&dir)?)
                    .await
                    .err()
                    .context("active work refuses maintenance")?
                    .downcast_ref::<maintenance_client::Busy>()
                    .is_some()
            );
            drop(work);
            let lease = maintenance_client::acquire(&socket_path(&dir)?).await?;
            assert_eq!(lease.health.device_id, health.device_id);
            assert!(node.maintenance.enter().is_err());
            let refused = crate::scheduler::run(
                node.clone(),
                "test".into(),
                "chat".into(),
                crate::scheduling::SessionScope::Main,
            )
            .await
            .expect_err("maintenance refuses a real scheduler turn");
            assert!(refused.downcast_ref::<Busy>().is_some());
            drop(lease);
            let resumed =
                tokio::time::timeout(Duration::from_secs(1), node.maintenance.enter_when_open())
                    .await?;
            drop(resumed);
            assert!(node.maintenance.enter().is_ok());
            let lease = maintenance_client::acquire(&socket_path(&dir)?).await?;
            config::private_write(&dir.join("update-pending.json"), b"{}")?;
            drop(lease);
            tokio::time::timeout(Duration::from_secs(1), async {
                loop {
                    if node.maintenance.state.lock().unwrap().mode == Mode::PendingActivation {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await?;
            assert!(node.maintenance.enter().is_err());
            assert_eq!(probe(&dir).await?.device_id, health.device_id);
            config::private_write(
                &dir.join("update-pending.json"),
                br#"{"phase":"confirmed"}"#,
            )?;
            assert!(matches!(
                maintenance_client::request(&socket_path(&dir)?, MaintenanceCommand::Commit)
                    .await?,
                maintenance_client::MaintenanceResponse::Committed(_)
            ));
            assert!(!dir.join("update-pending.json").exists());
            assert!(node.maintenance.enter().is_ok());
            Ok::<_, anyhow::Error>(())
        }
        .await;
        server.abort();
        let _ = server.await;
        node.shutdown().await;
        drop(node);
        assert!(
            !endpoint(&dir)?.is_held(),
            "the stopped listener releases its endpoint"
        );
        let device = crate::config::identity(&dir)?.device_id()?;
        remove_dir_if_exists(&vibeface_bridge::platform::ipc::runtime_dir(&device[..32])?)
            .with_context(|| format!("remove maintenance IPC directory for {device}"))?;
        std::fs::remove_dir_all(&dir)
            .with_context(|| format!("remove maintenance fixture directory {}", dir.display()))?;
        result
    }

    #[tokio::test]
    async fn a_terminal_join_runs_in_the_running_node_and_asking_again_only_reads_it() -> Result<()>
    {
        use crate::client::{JoinOwner, NodeJoin, start_node_join};
        use vibeface_secure::join::Ticket;
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("maintenance-join-{}", uuid::Uuid::new_v4()));
        config::private_dir(&dir)?;
        let dir = dir.canonicalize()?;
        config::private_write(
            &dir.join("data-epoch.json"),
            &crate::config::data_epoch_marker(),
        )?;
        let mut configuration = Config::local("127.0.0.1:4794".parse()?, vec![], false);
        // A relay nobody answers on keeps each join waiting.
        configuration.network.relays = vec![crate::net::Relay {
            url: "http://127.0.0.1:9".into(),
            token: None,
        }];
        configuration.save(&dir)?;
        config::private_write(
            &dir.join("identity.json"),
            &serde_json::to_vec(&LocalIdentity::generate())?,
        )?;
        let capability =
            crate::store::Store::open(dir.join("node.sqlite3"))?.bootstrap_capability()?;
        let node = Arc::new(Runtime::open(&dir).await?);
        let server = tokio::spawn(serve(node.clone(), dir.clone()));
        let link = |secret: u8| -> Result<String> {
            let entry = vibeface_secure::link::NodeLink::new(
                &LocalIdentity::generate().device_id()?,
                vec![],
                None,
            )?;
            Ok(Ticket::new(entry, [secret; 32])?.encode()?)
        };
        let nonce = || -> Result<(String, String)> {
            let pending: serde_json::Value =
                serde_json::from_slice(&std::fs::read(dir.join("join.json"))?)?;
            Ok((
                pending["link"].as_str().unwrap_or_default().to_owned(),
                pending["nonce"].as_str().unwrap_or_default().to_owned(),
            ))
        };
        let committed = || async {
            for _ in 0..100 {
                if dir.join("join.json").exists() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let result = async {
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    if probe(&dir).await.is_ok() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .context("the maintenance listener did not become ready")?;
            let first = link(7)?;
            assert_eq!(join(&dir, &first, "工作室 Mac").await?, NodeJoin::Waiting);
            committed().await;
            let (_, sent) = nonce()?;
            assert_eq!(
                join(&dir, &first, "工作室 Mac").await?,
                NodeJoin::Waiting,
                "the same link again reads the join"
            );
            assert_eq!(nonce()?.1, sent, "and sends no second request");
            assert!(
                start_node_join(
                    &node,
                    &link(8)?,
                    "工作室 Mac",
                    JoinOwner::Page(capability.capability.clone())
                )
                .await
                .unwrap_err()
                .to_string()
                .contains("another join is already running"),
                "the page does not cut off the terminal's join"
            );
            let second = link(9)?;
            assert_eq!(join(&dir, &second, "工作室 Mac").await?, NodeJoin::Waiting);
            committed().await;
            let (kept, replaced) = nonce()?;
            assert!(
                kept.ends_with(&second) && replaced != sent,
                "a new link from the terminal starts over"
            );
            let refused = join(&dir, "not a link", "工作室 Mac").await.unwrap_err();
            assert!(refused.downcast_ref::<Refused>().is_some(), "{refused:#}");
            Ok::<_, anyhow::Error>(())
        }
        .await;
        server.abort();
        let _ = server.await;
        let retired = Arc::downgrade(&node);
        node.shutdown().await;
        drop(node);
        let device = crate::config::identity(&dir)?.device_id()?;
        assert!(
            retired.upgrade().is_none(),
            "shutdown releases the pending local join task"
        );
        remove_dir_if_exists(&vibeface_bridge::platform::ipc::runtime_dir(&device[..32])?)
            .with_context(|| format!("remove maintenance IPC directory for {device}"))?;
        std::fs::remove_dir_all(&dir)
            .with_context(|| format!("remove maintenance fixture directory {}", dir.display()))?;
        result
    }
}
