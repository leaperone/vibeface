//! Everything the web settings and management pages do, from a terminal.
//!
//! Node settings, providers, reads and relay settings go over the owner-only maintenance socket
//! as this Node's local operator. Governance and the user's own signed writes go through
//! `vibeface client`, a management client with its own key, approved like a browser.

use crate::{data_dir, default_data_dir, onboarding, read_passphrase};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};
use std::{
    io::{IsTerminal, Read},
    path::{Path, PathBuf},
    time::Duration,
};
use vibeface_client::{self as client, ClientKey, Enrollment, Entry, Progress};
use vibeface_control::{
    ControlRequest,
    maintenance::{self, SecretString},
};
use zeroize::Zeroizing;

#[derive(Args)]
pub struct NodeDir {
    /// Node data directory.
    #[arg(long, env = "VIBEFACE_DATA_DIR", value_parser = data_dir, default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
}

/// The JSON a sugar command prints.
fn print(value: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn json_arg(text: Option<&str>) -> Result<Value> {
    let value: Value =
        serde_json::from_str(text.unwrap_or("{}")).context("params must be a JSON object")?;
    ensure!(value.is_object(), "params must be a JSON object");
    Ok(value)
}

/// `text`, or standard input when it is `-`, which keeps a secret off the command line.
fn arg_or_stdin(text: String) -> Result<String> {
    if text != "-" {
        return Ok(text);
    }
    let mut input = String::new();
    std::io::stdin()
        .take((1 << 20) + 1)
        .read_to_string(&mut input)
        .context("read standard input")?;
    ensure!(
        input.len() <= 1 << 20,
        "standard input holds more than 1 MiB"
    );
    Ok(input.trim_end_matches(['\r', '\n']).to_owned())
}

/// Calls `method` on the running Node as its local operator.
pub async fn operator(data_dir: &Path, method: &str, params: Value) -> Result<Value> {
    let socket = crate::inspect_socket(data_dir).await?;
    maintenance::call(&socket, method, params).await
}

#[derive(Args)]
pub struct Call {
    /// Client method, such as node_settings or rpc.
    pub method: String,
    /// Parameters as a JSON object.
    pub params: Option<String>,
    #[command(flatten)]
    pub node: NodeDir,
}

pub async fn call(options: Call) -> Result<()> {
    let params = json_arg(options.params.as_deref())?;
    print(&operator(&options.node.data_dir, &options.method, params).await?)
}

#[derive(Args)]
pub struct NodeOptions {
    #[command(flatten)]
    pub node: NodeDir,
    /// Print compact machine-readable JSON.
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub command: NodeAction,
}

#[derive(Subcommand)]
pub enum NodeAction {
    /// Show project roots, the bot and provider settings.
    Settings,
    /// Change project roots or the bot; what is not given stays.
    Configure {
        /// Project root; repeat for several. Replaces the current list.
        #[arg(long = "root", value_parser = crate::absolute_path)]
        roots: Vec<PathBuf>,
        /// Remove every project root.
        #[arg(long, conflicts_with = "roots")]
        no_roots: bool,
        /// The bot as JSON: {"provider","workspace","model","reasoning_effort"}.
        #[arg(long)]
        manager: Option<String>,
        /// Stop running a bot on this Node.
        #[arg(long, conflicts_with = "manager")]
        no_manager: bool,
    },
    /// Show whether this Node may write.
    WriteState,
    /// Confirm this Node may write again after it was restored.
    ConfirmWritable,
    /// Collect diagnostics.
    Diagnostics {
        #[arg(long)]
        since_ms: Option<i64>,
        #[arg(long)]
        until_ms: Option<i64>,
    },
    /// Create a single-use, ten-minute invite link for a new device (requires manager 6-digit approval).
    Invite {
        /// Write the invite link privately to a new owner-only file instead of printing it.
        #[arg(long)]
        secret_output: Option<PathBuf>,
    },
    /// List pending join requests waiting on this Node for manager approval.
    JoinRequests,
    /// Start over after this Node was removed from the personal network.
    Rejoin,
}

pub async fn node(options: NodeOptions) -> Result<()> {
    let dir = &options.node.data_dir;
    let result = match options.command {
        NodeAction::Settings => operator(dir, "node_settings", json!({})).await?,
        NodeAction::Configure {
            roots,
            no_roots,
            manager,
            no_manager,
        } => {
            let current = operator(dir, "node_settings", json!({})).await?;
            let roots = if no_roots {
                json!([])
            } else if roots.is_empty() {
                current["settings"]["roots"].clone()
            } else {
                json!(roots)
            };
            let manager = match (manager, no_manager) {
                (Some(manager), _) => {
                    serde_json::from_str(&manager).context("--manager must be JSON")?
                }
                (None, true) => Value::Null,
                (None, false) => current["settings"]["manager"].clone(),
            };
            operator(
                dir,
                "configure_node",
                json!({"roots":roots,"manager":manager}),
            )
            .await?
        }
        NodeAction::WriteState => operator(dir, "write_state", json!({})).await?,
        NodeAction::ConfirmWritable => operator(dir, "confirm_writable", json!({})).await?,
        NodeAction::Diagnostics { since_ms, until_ms } => {
            operator(
                dir,
                "diagnostics",
                json!({"since_ms":since_ms,"until_ms":until_ms}),
            )
            .await?
        }
        NodeAction::Invite { secret_output } => {
            if let Some(path) = secret_output.as_deref() {
                onboarding::ensure_new_private_output_target(path, "secret output file")?;
                let result = operator(dir, "node_invite", json!({})).await?;
                let link = Zeroizing::new(
                    result["link"]
                        .as_str()
                        .context("node returned no invite link")?
                        .to_owned(),
                );
                onboarding::write_new_private_secret(path, &link, "secret output file")?;
                onboarding::sanitize_node_invite_receipt(result)
            } else {
                operator(dir, "node_invite", json!({})).await?
            }
        }
        NodeAction::JoinRequests => onboarding::sanitize_pending_joins(
            operator(dir, "node_join_requests", json!({})).await?,
        ),
        NodeAction::Rejoin => operator(dir, "rejoin", json!({})).await?,
    };
    onboarding::print_json(&result, options.json)
}

#[derive(Args)]
pub struct ProviderOptions {
    #[command(flatten)]
    pub node: NodeDir,
    #[command(subcommand)]
    pub command: ProviderAction,
}

pub fn parse_provider(value: &str) -> Result<vibeface_control::provider::Provider, String> {
    use vibeface_control::provider::Provider;
    match value.trim().to_ascii_lowercase().as_str() {
        "codex" => Ok(Provider::Codex),
        "cursor" => Ok(Provider::Cursor),
        "claude" => Ok(Provider::Claude),
        "pi" => Ok(Provider::Pi),
        "opencode" => Ok(Provider::Opencode),
        "antigravity" | "agy" => Ok(Provider::Antigravity),
        _ => Err(format!("unknown provider '{value}'")),
    }
}

#[derive(Subcommand)]
pub enum ProviderAction {
    /// Change a provider: {"execution","execution_model","bin","connect_local","env"}.
    Configure {
        #[arg(value_parser = parse_provider)]
        provider: vibeface_control::provider::Provider,
        /// The change as a JSON object; absent fields keep their value. `-` reads it from
        /// standard input, for one holding API keys.
        change: String,
    },
    /// Check whether a provider is ready.
    Probe {
        #[arg(value_parser = parse_provider)]
        provider: vibeface_control::provider::Provider,
    },
    /// List a provider's models.
    Models {
        #[arg(value_parser = parse_provider)]
        provider: vibeface_control::provider::Provider,
    },
    /// Test the Codex App Server connection.
    TestCodex,
}

pub async fn provider(options: ProviderOptions) -> Result<()> {
    let dir = &options.node.data_dir;
    let result = match options.command {
        ProviderAction::Configure { provider, change } => {
            let mut change = json_arg(Some(&arg_or_stdin(change)?))?;
            change["provider"] = json!(provider.name());
            operator(dir, "configure_provider", change).await?
        }
        ProviderAction::Probe { provider } => {
            operator(dir, "provider_probe", json!({"provider":provider.name()})).await?
        }
        ProviderAction::Models { provider } => {
            operator(dir, "provider_models", json!({"provider":provider.name()})).await?
        }
        ProviderAction::TestCodex => operator(dir, "test_codex_app_server", json!({})).await?,
    };
    print(&result)
}

#[derive(Args)]
pub struct DeliveryOptions {
    #[command(flatten)]
    pub node: NodeDir,
    #[command(subcommand)]
    pub command: DeliveryAction,
}

#[derive(Subcommand)]
pub enum DeliveryAction {
    /// Show whether delivery is on and its wallet.
    Status,
    /// List delivery orders, newest first.
    List,
    /// Show one order.
    Get { order_id: String },
    /// Nodes in the public mesh that offer delivery.
    Providers,
}

pub async fn delivery(options: DeliveryOptions) -> Result<()> {
    let params = match options.command {
        DeliveryAction::Status => json!({"op":"status"}),
        DeliveryAction::List => json!({"op":"list"}),
        DeliveryAction::Get { order_id } => json!({"op":"get","order_id":order_id}),
        DeliveryAction::Providers => json!({"op":"providers"}),
    };
    print(&operator(&options.node.data_dir, "delivery", params).await?)
}

#[derive(Args)]
pub struct RelayOptions {
    #[command(flatten)]
    pub node: NodeDir,
    #[command(subcommand)]
    pub command: RelayAction,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Switch {
    On,
    Off,
}

#[derive(Subcommand)]
pub enum RelayAction {
    /// Show the public relay this Node volunteers and how others see it.
    Status,
    /// Offer this Node's relay to the public mesh, or stop.
    Volunteer {
        #[arg(value_enum)]
        state: Switch,
        /// The relay's URL as others reach it.
        #[arg(long)]
        url: Option<String>,
        /// Address the relay listens on.
        #[arg(long)]
        listen: Option<String>,
        /// Bytes a second read from each connection.
        #[arg(long)]
        rate: Option<u64>,
        /// Connections from outside the personal network held at once.
        #[arg(long)]
        max_clients: Option<u64>,
        /// Connections taken from one address.
        #[arg(long)]
        max_clients_per_ip: Option<u64>,
    },
}

fn relay_change(command: RelayAction) -> Option<Value> {
    let RelayAction::Volunteer {
        state,
        url,
        listen,
        rate,
        max_clients,
        max_clients_per_ip,
    } = command
    else {
        return None;
    };
    let mut change = json!({"volunteer":matches!(state, Switch::On)});
    for (key, value) in [
        ("url", url.map(Value::from)),
        ("listen", listen.map(Value::from)),
        ("rate", rate.map(Value::from)),
        ("max_clients", max_clients.map(Value::from)),
        ("max_clients_per_ip", max_clients_per_ip.map(Value::from)),
    ] {
        if let Some(value) = value {
            change[key] = value;
        }
    }
    Some(change)
}

pub async fn relay(options: RelayOptions) -> Result<()> {
    let dir = &options.node.data_dir;
    let result = match relay_change(options.command) {
        Some(change) => operator(dir, "configure_relay", change).await?,
        None => operator(dir, "relay_settings", json!({})).await?,
    };
    print(&result)
}

#[derive(Args)]
pub struct ConfigOptions {
    /// Return the running and restart status without echoing the supplied value.
    #[arg(long, global = true)]
    pub json: bool,
    #[command(flatten)]
    pub node: NodeDir,
    #[command(subcommand)]
    pub command: ConfigAction,
}

#[derive(Subcommand)]
pub enum ConfigAction {
    /// Set one config.json value, such as network.mesh.allow_private true or
    /// network.mesh.bootstrap '[...]'.
    /// The value is JSON, or text when it is not; null restores the default; `-` reads it from
    /// standard input.
    Set { key: String, value: String },
}

fn config_value(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
}

pub async fn config(options: ConfigOptions) -> Result<()> {
    let ConfigAction::Set { key, value } = options.command;
    let dir = options.node.data_dir;
    let result = crate::control(ControlRequest::ConfigSet {
        data_dir: dir.clone(),
        key: key.clone(),
        value: config_value(&arg_or_stdin(value)?),
    })
    .await?;
    if options.json {
        return onboarding::print_json(&result, true);
    }
    if result["restart_required"] == true {
        println!("Saved {key}; restart the Node to apply it.");
    } else {
        println!("Saved {key}.");
    }
    Ok(())
}

/// Where the management client keeps its key and how it unlocks it.
#[derive(Args)]
pub struct ClientAccess {
    /// Directory holding this client's sealed key.
    #[arg(long, global = true, env = "VIBEFACE_CLIENT_DIR", value_parser = data_dir, default_value_os_t = default_client_dir())]
    pub client_dir: PathBuf,
    /// Protected channel holding the client key passphrase: a file descriptor on Unix, a
    /// handle value on Windows.
    #[arg(long, global = true)]
    pub passphrase_fd: Option<i64>,
    /// Owner-private file holding the client key passphrase on one line (for non-interactive
    /// hosts such as `vibeface mcp`).
    #[arg(long, global = true, env = "VIBEFACE_CLIENT_PASSPHRASE_FILE")]
    pub passphrase_file: Option<PathBuf>,
    /// Gateway the client connects through; the local Node's by default.
    #[arg(long, global = true)]
    pub url: Option<String>,
    /// Target Node for an existing client or recovery. Defaults to the remembered/local Node.
    #[arg(long, global = true)]
    pub node: Option<String>,
    /// Node data directory, for the local Gateway and an empty Node's capability.
    #[arg(long, global = true, env = "VIBEFACE_DATA_DIR", value_parser = data_dir, default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
    /// Named identity profile beneath the client directory.
    #[arg(long, global = true)]
    pub profile: Option<String>,
    /// Print compact machine-readable JSON.
    #[arg(long, global = true)]
    pub json: bool,
    /// Private output file for an explicitly requested one-time decision token.
    #[arg(long, global = true)]
    pub secret_output: Option<PathBuf>,
}

fn default_client_dir() -> PathBuf {
    let home = default_data_dir();
    if home.as_os_str().is_empty() {
        return home;
    }
    home.with_file_name(".vibeface-client")
}

impl ClientAccess {
    pub(crate) fn resolved_client_dir(&self) -> Result<PathBuf> {
        match self.profile.as_deref() {
            None => Ok(self.client_dir.clone()),
            Some(name) => {
                ensure!(
                    !name.is_empty()
                        && name.len() <= 64
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
                    "profile must contain 1 to 64 letters, numbers, dashes or underscores"
                );
                Ok(self.client_dir.join("profiles").join(name))
            }
        }
    }

    pub(crate) fn unlock(&self) -> Result<ClientKey> {
        self.unlock_mode(!self.json)
    }

    pub(crate) fn unlock_non_interactive(&self) -> Result<ClientKey> {
        self.unlock_mode(false)
    }

    fn read_client_passphrase(
        &self,
        label: &'static str,
        confirm: bool,
        allow_tty: bool,
    ) -> Result<SecretString> {
        match (self.passphrase_file.as_deref(), self.passphrase_fd) {
            (Some(_), Some(_)) => {
                Err(onboarding::MachineError::conflicting_passphrase_sources().into())
            }
            (Some(path), None) => {
                onboarding::read_private_passphrase_file(path, "client key passphrase file")
            }
            (None, Some(fd)) => read_passphrase(Some(fd), label, false),
            (None, None) => {
                if let Ok(env_value) = std::env::var("VIBEFACE_CLIENT_PASSPHRASE") {
                    let env_value = Zeroizing::new(env_value);
                    onboarding::validate_passphrase_text(&env_value, "VIBEFACE_CLIENT_PASSPHRASE")
                } else if allow_tty {
                    read_passphrase(None, label, confirm)
                } else {
                    Err(onboarding::MachineError::missing_passphrase().into())
                }
            }
        }
    }

    fn unlock_mode(&self, allow_tty: bool) -> Result<ClientKey> {
        let dir = self.resolved_client_dir()?;
        ensure!(
            ClientKey::exists(&dir),
            "no client key yet; run vibeface client enroll or vibeface client create-network"
        );
        let passphrase = self.read_client_passphrase("client key passphrase", false, allow_tty)?;
        ClientKey::open(&dir, passphrase.as_str())
    }

    /// The existing key, or a new one sealed with a passphrase from the configured protected
    /// source (or entered at the terminal in interactive mode).
    fn unlock_or_create(&self) -> Result<ClientKey> {
        let dir = self.resolved_client_dir()?;
        if ClientKey::exists(&dir) {
            return self.unlock();
        }
        let passphrase =
            self.read_client_passphrase("new client key passphrase", true, !self.json)?;
        ClientKey::create(&dir, passphrase.as_str())
    }

    /// Explicit routing overrides retain the enrolled identity and network.
    pub(crate) fn entry(&self, key: &ClientKey) -> Result<Option<Entry>> {
        if self.url.is_none() && self.node.is_none() {
            return Ok(None);
        }
        let remembered = key.entry();
        Ok(Some(Entry {
            origin: self
                .url
                .clone()
                .or_else(|| remembered.map(|entry| entry.origin.clone()))
                .context("this target needs --url or a remembered Gateway")?,
            node_id: self
                .node
                .clone()
                .or_else(|| remembered.map(|entry| entry.node_id.clone()))
                .context("this target needs --node or an enrolled entry")?,
        }))
    }

    /// The local Node's Gateway and device ID, or `--url` with `node`.
    async fn local_entry(&self, node: Option<String>) -> Result<Entry> {
        let node = node.or_else(|| self.node.clone());
        if let (Some(origin), Some(node_id)) = (&self.url, &node) {
            let entry = Entry {
                origin: origin.clone(),
                node_id: node_id.clone(),
            };
            client::Endpoint::Gateway(entry.clone()).validate()?;
            return Ok(entry);
        }
        let info = crate::inspect_node(&self.data_dir).await;
        let origin = match (&self.url, &info) {
            (Some(url), _) => url.clone(),
            (None, Ok(info)) => local_origin_for(info),
            (None, Err(error)) => bail!("no local Node ({error:#}); pass --url"),
        };
        let node_id = match (node, &info) {
            (Some(node), _) => node,
            (None, Ok(info)) => info.device_id.clone(),
            (None, Err(error)) => bail!("no local Node ({error:#})"),
        };
        let entry = Entry { origin, node_id };
        client::Endpoint::Gateway(entry.clone()).validate()?;
        Ok(entry)
    }

    /// The one-time capability `init` left for whoever creates the network on this Node.
    fn capability(&self) -> Result<Zeroizing<String>> {
        let bytes = Zeroizing::new(
            vibeface_bridge::platform::privatefs::read_private_bounded(
                &self.data_dir.join("bootstrap.json"),
                4096,
                "the bootstrap capability",
            )
            .context("this Node has no unused capability; run this on the Node's computer")?,
        );
        let value: Value = serde_json::from_slice(&bytes)?;
        Ok(Zeroizing::new(
            value["capability"]
                .as_str()
                .context("bootstrap.json is damaged")?
                .to_owned(),
        ))
    }

    async fn capability_for(&self, entry: &Entry) -> Result<Zeroizing<String>> {
        let info = crate::inspect_node(&self.data_dir).await?;
        info.require_identity(&vibeface_control::inspection::NodeIdentity {
            data_dir: std::fs::canonicalize(&self.data_dir)?, device_id: entry.node_id.clone(),
        }).context("setup capability belongs to the local Node; select it or recover an initialized remote Node")?;
        self.capability()
    }
}

/// Selects the local HTTP Gateway origin for a Node: `public_url` when web is enabled, or
/// loopback `local_listen` when running headless (`--no-web`).
pub(crate) fn local_origin_for(info: &vibeface_control::inspection::Inspection) -> String {
    if info.web_enabled {
        info.public_url.clone()
    } else {
        format!("http://{}", info.local_listen)
    }
}

/// Resolves the Gateway origin for `client enroll`: explicit `--url`, matching local Node
/// (routed via `local_listen` under `--no-web`), direct LAN ticket (`""`), or fail closed.
pub(crate) fn resolve_enroll_origin(
    explicit_url: Option<&str>,
    local_info: Option<&vibeface_control::inspection::Inspection>,
    target_node_id: &str,
    has_lan_addr: bool,
) -> Result<String> {
    if let Some(url) = explicit_url {
        client::Endpoint::Gateway(Entry {
            origin: url.to_owned(),
            node_id: target_node_id.to_owned(),
        })
        .validate()?;
        return Ok(url.to_owned());
    }
    if let Some(info) = local_info
        && info.device_id == target_node_id
    {
        let origin = local_origin_for(info);
        client::Endpoint::Gateway(Entry {
            origin: origin.clone(),
            node_id: target_node_id.to_owned(),
        })
        .validate()?;
        return Ok(origin);
    }
    if has_lan_addr {
        return Ok(String::new());
    }
    Err(onboarding::MachineError::missing_enroll_gateway().into())
}

#[derive(Args)]
pub struct ClientOptions {
    #[command(flatten)]
    pub access: ClientAccess,
    #[command(subcommand)]
    pub command: ClientAction,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Settle {
    Approve,
    Veto,
}

#[derive(Subcommand)]
pub enum ClientAction {
    #[command(flatten)]
    Lifecycle(crate::client_lifecycle::LifecycleCommand),
    #[command(flatten)]
    Access(crate::cli_client::ClientCommand),
    /// Create a personal network on this empty Node, with this client as its first manager.
    CreateNetwork {
        /// Where to save the new recovery file; it must not exist yet.
        #[arg(long, value_parser = crate::absolute_path)]
        recovery_file: PathBuf,
        /// This client's name in the network.
        #[arg(long, default_value = "CLI")]
        name: String,
        /// The Node's name in the network.
        #[arg(long)]
        node_name: Option<String>,
        /// Protected channel holding the recovery password.
        #[arg(long)]
        recovery_password_fd: Option<i64>,
        /// Owner-private file holding the recovery password on one line.
        #[arg(long, conflicts_with = "recovery_password_fd")]
        recovery_password_file: Option<PathBuf>,
    },
    /// Join a personal network with an invite link; a manager approves it.
    Enroll {
        /// The invite link; `-` reads it from standard input (required in --json/--no-wait mode).
        #[arg(required_unless_present = "resume", conflicts_with = "resume")]
        link: Option<String>,
        #[arg(long, default_value = "CLI")]
        name: String,
        /// Return the current enrollment snapshot immediately without polling; repeat with --resume.
        #[arg(long)]
        no_wait: bool,
        /// Resume the saved pending enrollment without supplying the invitation link again.
        #[arg(long)]
        resume: bool,
        /// Write the confirmation short code atomically to a new owner-only file when confirming.
        #[arg(long)]
        code_output: Option<PathBuf>,
    },
    /// Show this client's membership and the directory.
    Status,
    /// Create an invite link for a new device.
    Invite,
    /// List the devices waiting to join.
    Requests,
    /// Start the manager confirmation challenge for a pending join without blocking or granting.
    ConfirmJoin { join_id: String },
    /// Approve or reject a device waiting to join.
    Approve {
        join_id: String,
        /// Let the device manage the network.
        #[arg(long)]
        manage: bool,
        /// The short code the joining device shows; asked for when absent in interactive mode.
        #[arg(long, conflicts_with = "code_file")]
        code: Option<String>,
        /// Owner-private file holding the short code shown by the joining device.
        #[arg(long, conflicts_with_all = ["code", "reject"])]
        code_file: Option<PathBuf>,
        #[arg(long, conflicts_with_all = ["manage", "code", "code_file"])]
        reject: bool,
    },
    /// Rename a device or change whether it manages the network.
    Grant {
        device_id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, conflicts_with = "no_manage")]
        manage: bool,
        #[arg(long)]
        no_manage: bool,
    },
    /// Remove a device from the network; your own ID leaves it.
    Revoke { device_id: String },
    /// Approve the waiting recovery now, or stop it.
    Recovery {
        #[arg(value_enum)]
        decision: Settle,
    },
    /// Recover the network with a recovery file; it takes effect after the recovery wait.
    Recover {
        #[arg(long, value_parser = crate::absolute_path)]
        recovery_file: PathBuf,
        /// Where to save the recovery file that replaces it; it must not exist yet.
        #[arg(long, value_parser = crate::absolute_path, required_unless_present = "review")]
        new_recovery_file: Option<PathBuf>,
        #[arg(long, default_value = "CLI")]
        name: String,
        /// Retained Member[] as JSON, @FILE, or - for stdin. Keep the connected Node;
        /// omit this new client, which joins as a manager. Omit to retain all current members.
        #[arg(long, value_name = "JSON|@FILE|-")]
        members: Option<String>,
        /// Print verified candidate members without creating a recovery file or submitting recovery.
        #[arg(long, conflicts_with = "members")]
        review: bool,
        /// Protected channel holding the recovery password.
        #[arg(long)]
        recovery_password_fd: Option<i64>,
        /// Owner-private file holding the recovery password on one line.
        #[arg(long, conflicts_with = "recovery_password_fd")]
        recovery_password_file: Option<PathBuf>,
    },
    /// Discover non-interactive setup, Bot, ticket and remote-control commands.
    Capabilities,
    /// Call a client method as this management client.
    Call {
        method: String,
        params: Option<String>,
    },
}

fn cli_capabilities() -> Value {
    json!({
        "schema_version": 1,
        "operations": [
            { "method": "nodes", "command": "client nodes", "kind": "read" },
            { "method": "node_settings", "command": "client node-settings", "kind": "read" },
            { "method": "configure_node", "command": "node", "kind": "write" },
            { "method": "configure_provider", "command": "provider", "kind": "write" },
            { "method": "probe_providers", "command": "client probe-providers", "kind": "read" },
            { "method": "ticket_create", "command": "ticket create", "kind": "write" },
            { "method": "ticket_list", "command": "ticket list", "kind": "read" },
            { "method": "ticket_get", "command": "ticket get", "kind": "read" },
            { "method": "ticket_cancel", "command": "ticket cancel", "kind": "write" },
            { "method": "ticket_logs", "command": "ticket logs", "kind": "read" },
            { "method": "bot_list", "command": "bot list", "kind": "read" },
            { "method": "bot_create", "command": "bot create", "kind": "write" },
            { "method": "bot_get", "command": "bot get", "kind": "read" },
            { "method": "bot_update", "command": "bot update", "kind": "write" },
            { "method": "bot_send", "command": "bot send", "kind": "write" },
            { "method": "bot_decide", "command": "bot decide", "kind": "write" },
            { "method": "bot_import_turn", "command": "bot import-turn", "kind": "write" },
            { "method": "bot_import_status", "command": "bot import-status", "kind": "read" },
            { "method": "node_chat", "command": "chat", "kind": "write" },
            { "method": "pending_joins", "command": "client pending-joins", "kind": "read" },
            { "method": "approve_join", "command": "client approve", "kind": "write" }
        ],
        "local_lifecycle": [
            { "command": "client create-network", "core_methods": ["recover"] },
            { "command": "client enroll", "core_methods": ["join_check", "join", "join_status"] },
            { "command": "client status", "core_methods": ["directory", "authenticate"] },
            { "command": "client invite", "core_methods": ["invite"] },
            { "command": "client requests", "core_methods": ["join_status"] },
            { "command": "client approve", "core_methods": ["approve"] },
            { "command": "client confirm-join", "core_methods": ["join_status", "approve"] },
            { "command": "client grant", "core_methods": ["grant"] },
            { "command": "client revoke", "core_methods": ["revoke"] },
            { "command": "client recovery", "core_methods": ["approve_recovery", "veto"] },
            { "command": "client recover", "core_methods": ["recovery_state", "recover"] },
            { "command": "client identity-plan", "core_methods": ["recover"] },
            { "command": "client node-join-status", "core_methods": ["node_join_status"] },
            { "command": "client node-join-check", "core_methods": ["node_join_check"] },
            { "command": "client node-join-cancel", "core_methods": ["node_join_cancel"] },
            { "command": "client withdraw-enrollment", "core_methods": ["join_withdraw"] },
            { "command": "client discard-enrollment", "core_methods": [] }
        ],
        "onboarding": {
            "non_interactive": true,
            "installers": [
                {"platform": "posix", "command": "bash install.sh --json", "required": ["--install-root", "--bin-dir"]},
                {"platform": "windows", "command": "scripts/install.ps1 -Json", "required": ["-InstallRoot", "-BinDir"]}
            ],
            "errors": { "stream": "stderr", "fields": ["error.code", "error.message"], "optional": ["error.action"] },
            "secret_channels": [
                "--passphrase-file",
                "--passphrase-fd",
                "--recovery-password-file",
                "--recovery-password-fd",
                "--code-file",
                "--code-output",
                "--secret-output",
                "stdin(-)"
            ],
            "commands": [
                { "name": "init", "command": "init --json", "scope": "local_node", "non_interactive": true },
                { "name": "serve", "command": "serve", "scope": "local_node", "foreground": true },
                { "name": "node_status", "command": "status --json", "scope": "local_node" },
                { "name": "config_set", "command": "config --json set", "scope": "local_node" },
                { "name": "mesh_status", "command": "mesh status --json", "scope": "local_node" },
                { "name": "mesh_share", "command": "mesh share --json", "scope": "local_node" },
                { "name": "mesh_records", "command": "mesh records --json", "scope": "local_node" },
                { "name": "mesh_bootstrap_add", "command": "mesh bootstrap --json add", "scope": "local_node" },
                { "name": "mesh_bootstrap_remove", "command": "mesh bootstrap --json remove", "scope": "local_node" },
                { "name": "client_status", "command": "client --json status", "scope": "client" },
                { "name": "create_network", "command": "client --json create-network", "scope": "local_lifecycle", "secret_inputs": ["--passphrase-file", "--passphrase-fd", "--recovery-password-file", "--recovery-password-fd"] },
                { "name": "identity_plan", "command": "client --json identity-plan", "scope": "local_lifecycle", "secret_inputs": ["--passphrase-file", "--passphrase-fd", "--recovery-password-file", "--recovery-password-fd"] },
                { "name": "node_invite", "command": "node invite --json", "scope": "local_node", "secret_outputs": ["--secret-output"] },
                { "name": "client_invite", "command": "client --json invite", "scope": "manager", "secret_outputs": ["--secret-output"] },
                { "name": "node_join", "command": "join --json --no-wait -", "scope": "local_node", "secret_inputs": ["stdin(-)"], "secret_outputs": ["--code-output"] },
                { "name": "node_join_status", "command": "client --json node-join-status", "scope": "local_node", "secret_outputs": ["--code-output"] },
                { "name": "node_join_check", "command": "client --json node-join-check -", "scope": "local_node", "secret_inputs": ["stdin(-)"] },
                { "name": "node_join_cancel", "command": "client --json node-join-cancel", "scope": "local_node" },
                { "name": "client_enroll", "command": "client --json enroll --no-wait -", "scope": "local_lifecycle", "secret_inputs": ["stdin(-)", "--passphrase-file", "--passphrase-fd"], "secret_outputs": ["--code-output"], "resume_flag": "--resume" },
                { "name": "discard_enrollment", "command": "client --json discard-enrollment", "scope": "local_lifecycle" },
                { "name": "withdraw_enrollment", "command": "client --json withdraw-enrollment", "scope": "local_lifecycle" },
                { "name": "list_requests", "command": "client --json requests", "scope": "manager" },
                { "name": "reject_join", "command": "client --json approve --reject", "scope": "manager" },
                { "name": "confirm_join", "command": "client --json confirm-join", "scope": "manager" },
                { "name": "approve_join", "command": "client --json approve", "scope": "manager", "secret_inputs": ["--code-file", "--code"] }
            ]
        }
    })
}

pub async fn client(options: ClientOptions) -> Result<()> {
    let access = options.access;
    match options.command {
        ClientAction::Capabilities => onboarding::print_json(&cli_capabilities(), access.json),
        ClientAction::Lifecycle(command) => crate::client_lifecycle::run(&access, command).await,
        ClientAction::Access(command) => crate::cli_client::run(&access, command).await,
        ClientAction::CreateNetwork {
            recovery_file,
            name,
            node_name,
            recovery_password_fd,
            recovery_password_file,
        } => {
            ensure!(
                access.passphrase_fd != Some(0) || recovery_password_fd != Some(0),
                "the client passphrase and recovery password cannot both come from standard input"
            );
            let entry = access.local_entry(None).await?;
            let entry_node_id = entry.node_id.clone();
            let capability = access.capability_for(&entry).await?;
            let password = onboarding::read_recovery_password(
                recovery_password_file.as_deref(),
                recovery_password_fd,
                "recovery password",
                true,
                !access.json,
            )?;
            let mut key = access.unlock_or_create()?;
            client::IdentityPlan::discard_applied(&key, password.as_str())?;
            let mut pending = if client::IdentityPlan::exists(&key) {
                let info = client::IdentityPlan::inspect(&key, password.as_str())?
                    .context("pending identity operation missing")?;
                ensure!(
                    info.kind == client::IdentityPlanKind::Creation
                        && info.target == entry
                        && info.backup_path == recovery_file,
                    "another identity operation is pending; inspect it with client identity-plan status"
                );
                client::IdentityPlan::load(&key, password.as_str())?
            } else {
                client::prepare_create(
                    &key,
                    entry,
                    &capability,
                    &name,
                    node_name.as_deref(),
                    &recovery_file,
                    password.as_str(),
                )
                .await?
            };
            let backup_sha256 = pending.backup_sha256();
            if !access.json {
                eprintln!(
                    "Recovery backup saved and verified: {} (SHA-256 {})",
                    pending.backup_path().display(),
                    backup_sha256
                );
            }
            let created = pending.submit(&mut key).await?;
            let state = pending.state();
            if state == client::IdentityOperationState::Applied {
                pending.discard()?;
            }
            if access.json {
                return onboarding::print_json(
                    &json!({
                        "network_id": created["network_id"],
                        "principal": created["principal"],
                        "client_id": key.device_id(),
                        "node_id": entry_node_id,
                        "recovery_file": recovery_file,
                        "backup_sha256": backup_sha256,
                        "state": state,
                    }),
                    true,
                );
            }
            println!(
                "Personal network {} created; this client manages it.",
                created["network_id"].as_str().unwrap_or_default()
            );
            println!(
                "Keep {} and its password safe: they recover the network.",
                recovery_file.display()
            );
            Ok(())
        }
        ClientAction::Enroll {
            link,
            name,
            no_wait,
            resume,
            code_output,
        } => {
            if let Some(path) = code_output.as_deref() {
                onboarding::ensure_new_private_output_target(path, "code output file")?;
            }
            if access.json && !no_wait && code_output.is_none() {
                return Err(
                    onboarding::MachineError::non_interactive_enroll_requires_code_channel().into(),
                );
            }
            if resume {
                ensure!(
                    access.node.is_none() && access.url.is_none(),
                    "saved enrollment retains its original target; omit --url and --node"
                );
                let mut key = access.unlock()?;
                ensure!(
                    Enrollment::pending(&key),
                    "no saved enrollment to resume; start one with vibeface client enroll"
                );
                return run_enrollment(
                    &mut key,
                    EnrollmentStart::Resume,
                    &access,
                    no_wait,
                    code_output.as_deref(),
                )
                .await;
            }
            ensure!(
                access.node.is_none(),
                "an invitation already selects its Node; omit --node when enrolling"
            );
            let raw_link = link.context("invitation link is required unless --resume is set")?;
            ensure!(
                raw_link != "-" || access.passphrase_fd != Some(0),
                "the invite link and the passphrase cannot both come from standard input"
            );
            let link = onboarding::read_bounded_invite(raw_link, !(access.json || no_wait))?;
            let (target_node_id, has_lan_addr) = Enrollment::invite_target(&link)
                .map_err(|_| onboarding::MachineError::invalid_invite("invalid invitation link"))?;
            let local_info = if access.url.is_none() {
                crate::inspect_node(&access.data_dir).await.ok()
            } else {
                None
            };
            let origin = resolve_enroll_origin(
                access.url.as_deref(),
                local_info.as_ref(),
                &target_node_id,
                has_lan_addr,
            )?;
            let dir = access.resolved_client_dir()?;
            let mut key = if ClientKey::exists(&dir) {
                access.unlock()?
            } else {
                let prepared_passphrase = if access.json
                    || access.passphrase_file.is_some()
                    || access.passphrase_fd.is_some()
                    || std::env::var_os("VIBEFACE_CLIENT_PASSPHRASE").is_some()
                {
                    Some(access.read_client_passphrase("new client key passphrase", true, false)?)
                } else {
                    None
                };
                Enrollment::preflight_target(&origin, &link, &name).await?;
                match prepared_passphrase {
                    Some(passphrase) => ClientKey::create(&dir, passphrase.as_str())?,
                    None => access.unlock_or_create()?,
                }
            };
            run_enrollment(
                &mut key,
                EnrollmentStart::Start { origin, link, name },
                &access,
                no_wait,
                code_output.as_deref(),
            )
            .await
        }
        ClientAction::Recover {
            recovery_file,
            new_recovery_file,
            name,
            members,
            review,
            recovery_password_fd,
            recovery_password_file,
        } => {
            ensure!(
                members.as_deref() != Some("-")
                    || (access.passphrase_fd != Some(0) && recovery_password_fd != Some(0)),
                "--members and passwords cannot both come from standard input"
            );
            let members: Option<Vec<_>> = members
                .as_deref()
                .map(|source| {
                    let raw = if source == "-" {
                        let mut s = String::new();
                        std::io::Read::read_to_string(&mut std::io::stdin().lock(), &mut s)?;
                        s
                    } else if let Some(path) = source.strip_prefix('@') {
                        std::fs::read_to_string(path)?
                    } else {
                        source.to_owned()
                    };
                    let doc: Value = serde_json::from_str(&raw)?;
                    serde_json::from_value(doc)
                        .context("--members must be a JSON array of Member objects")
                })
                .transpose()?;
            ensure!(
                access.passphrase_fd != Some(0) || recovery_password_fd != Some(0),
                "the client passphrase and recovery password cannot both come from standard input"
            );
            let entry = access.local_entry(None).await?;
            let password = onboarding::read_recovery_password(
                recovery_password_file.as_deref(),
                recovery_password_fd,
                "recovery password",
                false,
                !access.json,
            )?;
            let mut key = access.unlock_or_create()?;
            if review {
                let saved = client::IdentityPlan::inspect(&key, password.as_str())?;
                let (source, review) = if saved
                    .is_some_and(|info| info.state != client::IdentityOperationState::Applied)
                {
                    (
                        "saved_plan",
                        client::IdentityPlan::recovery_review(&key, password.as_str(), &entry)?,
                    )
                } else {
                    (
                        "current_state",
                        client::review_recovery(
                            &key,
                            entry,
                            &recovery_file,
                            password.as_str(),
                            client::RecoveryOptions {
                                name: &name,
                                capability: None,
                                members: None,
                            },
                        )
                        .await?,
                    )
                };
                let mut result = serde_json::to_value(review)?;
                result["source"] = json!(source);
                return onboarding::print_json(&result, access.json);
            }
            let new_recovery_file =
                new_recovery_file.context("--new-recovery-file is required to submit recovery")?;
            client::IdentityPlan::discard_applied(&key, password.as_str())?;
            let capability = access.capability_for(&entry).await.ok();
            let mut pending = if client::IdentityPlan::exists(&key) {
                let pending = client::IdentityPlan::load(&key, password.as_str())?;
                pending.validate_recovery_intent(
                    &entry,
                    &new_recovery_file,
                    &name,
                    members.as_deref(),
                )?;
                pending
            } else {
                client::prepare_recovery(
                    &key,
                    entry,
                    &recovery_file,
                    password.as_str(),
                    &new_recovery_file,
                    client::RecoveryOptions {
                        name: &name,
                        capability: capability.as_deref().map(String::as_str),
                        members: members.as_deref(),
                    },
                )
                .await?
            };
            let backup_sha256 = pending.backup_sha256();
            if !access.json {
                eprintln!(
                    "Recovery members: {}",
                    serde_json::to_string(
                        pending
                            .recovery_members()
                            .context("recovery members missing")?
                    )?
                );
                eprintln!(
                    "Recovery backup saved and verified: {} (SHA-256 {})",
                    pending.backup_path().display(),
                    backup_sha256
                );
            }
            let result = pending.submit(&mut key).await?;
            let state = pending.state();
            if state == client::IdentityOperationState::Applied {
                pending.discard()?;
            }
            if !access.json {
                eprintln!(
                    "Recovery state: {state:?}; recovery file: {}",
                    new_recovery_file.display()
                );
            }
            onboarding::print_json(
                &json!({
                    "principal": result["principal"],
                    "recovery": result["recovery"],
                    "state": state,
                    "recovery_file": new_recovery_file,
                    "backup_sha256": backup_sha256,
                }),
                access.json,
            )
        }
        command => {
            let key = access.unlock()?;
            let entry = access.entry(&key)?;
            let mut session = key.connect(entry.as_ref()).await?;
            signed(
                &mut session,
                command,
                access.json,
                access.secret_output.as_deref(),
            )
            .await
        }
    }
}

enum EnrollmentStart {
    Start {
        origin: String,
        link: Zeroizing<String>,
        name: String,
    },
    Resume,
}

async fn run_enrollment(
    key: &mut ClientKey,
    start: EnrollmentStart,
    access: &ClientAccess,
    no_wait: bool,
    code_output: Option<&Path>,
) -> Result<()> {
    let client_id = key.device_id().to_owned();
    let joined = {
        let mut enrollment = match start {
            EnrollmentStart::Start { origin, link, name } => {
                Enrollment::start(key, &origin, &link, &name).await?
            }
            EnrollmentStart::Resume => Enrollment::resume(key).await?,
        };
        let join_id = enrollment.join_id.clone();
        let mut shown: Option<Zeroizing<String>> = None;
        let mut code_written = false;
        loop {
            match enrollment.poll().await? {
                Progress::Waiting => {
                    if no_wait {
                        if access.json {
                            onboarding::print_json(
                                &json!({
                                    "status": "waiting",
                                    "join_id": join_id,
                                    "client_id": client_id,
                                    "joined": false,
                                }),
                                true,
                            )?;
                        } else {
                            println!("Waiting for manager approval (join_id: {join_id}).");
                        }
                        return Ok(());
                    }
                }
                Progress::Code(code) => {
                    let code = Zeroizing::new(code);
                    if let Some(path) = code_output
                        && !code_written
                    {
                        onboarding::write_new_private_secret(path, &code, "code output file")?;
                        code_written = true;
                    }
                    if no_wait {
                        if access.json {
                            let payload = if code_output.is_some() {
                                json!({
                                    "status": "confirming",
                                    "join_id": join_id,
                                    "client_id": client_id,
                                    "joined": false,
                                    "code_saved": true,
                                })
                            } else {
                                json!({
                                    "status": "confirming",
                                    "join_id": join_id,
                                    "client_id": client_id,
                                    "joined": false,
                                    "code": code.as_str(),
                                })
                            };
                            onboarding::print_json(&payload, true)?;
                        } else if code_output.is_some() {
                            println!("Short code saved privately (join_id: {join_id}).");
                        } else {
                            eprintln!(
                                "Short code {}: check that the approving device shows the same.",
                                code.as_str()
                            );
                        }
                        return Ok(());
                    }
                    if !access.json
                        && code_output.is_none()
                        && shown.as_ref().map(|s| s.as_str()) != Some(code.as_str())
                    {
                        eprintln!(
                            "Short code {}: check that the approving device shows the same.",
                            code.as_str()
                        );
                        shown = Some(code);
                    }
                }
                Progress::Joined => {
                    let endpoint = enrollment.endpoint();
                    let (network, _entry) = enrollment.finish()?;
                    break (join_id, network, endpoint);
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    let (join_id, network, endpoint) = joined;
    key.remember_endpoint(&network, endpoint)?;
    if access.json {
        return onboarding::print_json(
            &json!({
                "status": "joined",
                "join_id": join_id,
                "network_id": network,
                "client_id": key.device_id(),
                "joined": true,
            }),
            true,
        );
    }
    println!("Joined personal network {network}.");
    Ok(())
}

async fn signed(
    session: &mut client::Session<'_>,
    command: ClientAction,
    compact: bool,
    secret_output: Option<&Path>,
) -> Result<()> {
    let result = match command {
        ClientAction::Status => {
            let mut authenticated = session.call("authenticate", json!({})).await?;
            json!({"principal":authenticated["principal"].take(),"view":authenticated["view"].take()})
        }
        ClientAction::Invite => {
            if let Some(path) = secret_output {
                onboarding::ensure_new_private_output_target(path, "secret output file")?;
                let link = Zeroizing::new(session.invite().await?);
                onboarding::write_new_private_secret(path, &link, "secret output file")?;
                if compact {
                    return onboarding::print_json(
                        &json!({
                            "single_use": true,
                            "expires_in_seconds": 600,
                            "secret_saved": true,
                        }),
                        true,
                    );
                }
                println!("Invite link saved privately.");
                println!("The link works once, for ten minutes.");
                return Ok(());
            }
            let link = session.invite().await?;
            if compact {
                return onboarding::print_json(
                    &json!({"link":link,"single_use":true,"expires_in_seconds":600}),
                    true,
                );
            }
            println!("{link}");
            println!("The link works once, for ten minutes.");
            return Ok(());
        }
        ClientAction::Requests => {
            let requests: Vec<Value> = session
                .requests()
                .await?
                .into_iter()
                .map(onboarding::sanitize_join_receipt)
                .collect();
            json!(requests)
        }
        ClientAction::ConfirmJoin { join_id } => {
            let request = session.confirm_join(&join_id).await?;
            onboarding::confirm_join_receipt(&request)
        }
        ClientAction::Approve {
            join_id,
            manage,
            code,
            code_file,
            reject,
        } => {
            if reject {
                onboarding::sanitize_join_receipt(session.reject_join(&join_id).await?)
            } else {
                let expected = match (code, code_file) {
                    (Some(_), Some(_)) => {
                        bail!("use either --code or --code-file, not both")
                    }
                    (Some(code), None) => Some(onboarding::validate_approval_code(code)?),
                    (None, Some(path)) => Some(onboarding::read_private_code_file(&path)?),
                    (None, None) => {
                        if compact || !std::io::stdin().is_terminal() {
                            return Err(onboarding::MachineError::missing_approval_code().into());
                        }
                        None
                    }
                };
                approve(session, &join_id, manage, expected).await?
            }
        }
        ClientAction::Grant {
            device_id,
            name,
            manage,
            no_manage,
        } => {
            let manage = (manage || no_manage).then_some(manage);
            session.grant(&device_id, name.as_deref(), manage).await?["principal"].take()
        }
        ClientAction::Revoke { device_id } => session.revoke(&device_id).await?["principal"].take(),
        ClientAction::Recovery { decision } => {
            let mut settled = session
                .settle_recovery(matches!(decision, Settle::Approve))
                .await?;
            json!({"view":settled["view"].take()})
        }
        ClientAction::Call { method, params } => {
            session.call(&method, json_arg(params.as_deref())?).await?
        }
        ClientAction::CreateNetwork { .. }
        | ClientAction::Enroll { .. }
        | ClientAction::Recover { .. }
        | ClientAction::Capabilities
        | ClientAction::Lifecycle(_)
        | ClientAction::Access(_) => unreachable!("handled before connecting"),
    };
    onboarding::print_json(&result, compact)
}

/// Both approval steps: confirm, compare the short codes, then sign the grant.
async fn approve(
    session: &mut client::Session<'_>,
    join_id: &str,
    manage: bool,
    expected: Option<Zeroizing<String>>,
) -> Result<Value> {
    session.confirm_join(join_id).await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10 * 60);
    let code = loop {
        if let Some(code) = session.join_code(join_id).await? {
            break Zeroizing::new(code);
        }
        ensure!(
            tokio::time::Instant::now() < deadline,
            "the joining device did not answer; run this again to keep waiting"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    match expected {
        Some(expected) => {
            if expected.as_str() != code.as_str() {
                return Err(onboarding::MachineError::code_mismatch().into());
            }
        }
        None => {
            if !std::io::stdin().is_terminal() {
                return Err(onboarding::MachineError::missing_approval_code().into());
            }
            eprintln!(
                "Short code {}. Does the joining device show the same? [y/N]",
                code.as_str()
            );
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            ensure!(
                answer.trim().eq_ignore_ascii_case("y"),
                "not approved; reject the join if the codes differ"
            );
        }
    }
    Ok(onboarding::sanitize_join_receipt(
        session.grant_join(join_id, manage).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vibeface_bridge::platform::privatefs;

    fn test_dir(label: &str) -> Result<PathBuf> {
        let dir = std::env::temp_dir().join(format!("vf-manage-{label}-{}", uuid::Uuid::new_v4()));
        privatefs::create_dir(&dir)?;
        Ok(dir)
    }

    fn base_access(client_dir: PathBuf, json: bool) -> ClientAccess {
        ClientAccess {
            client_dir,
            passphrase_fd: None,
            passphrase_file: None,
            url: None,
            node: None,
            data_dir: PathBuf::from("/tmp/vf-unused-node"),
            profile: None,
            json,
            secret_output: None,
        }
    }

    #[test]
    fn unlock_or_create_supports_passphrase_file_for_first_ever_identity() -> Result<()> {
        let dir = test_dir("first-create")?;
        let client_dir = dir.join("client");
        let pass_file = dir.join("client.pass");
        onboarding::write_new_private_secret(
            &pass_file,
            "first-ever-passphrase-1234",
            "test passphrase file",
        )?;

        let mut access = base_access(client_dir.clone(), true);
        access.passphrase_file = Some(pass_file.clone());
        assert!(!ClientKey::exists(&client_dir));
        let created = access.unlock_or_create()?;
        assert!(ClientKey::exists(&client_dir));

        let reopened = access.unlock()?;
        assert_eq!(created.device_id(), reopened.device_id());

        // Missing passphrase in --json mode fails closed without TTY
        let no_secret = base_access(client_dir.clone(), true);
        let err = no_secret.unlock().err().expect("must fail closed");
        let payload = onboarding::json_error_payload(&err);
        assert_eq!(payload["error"]["code"], "missing_passphrase");

        // Conflicting --passphrase-file and --passphrase-fd fails closed
        let mut both = base_access(client_dir, true);
        both.passphrase_file = Some(pass_file);
        both.passphrase_fd = Some(3);
        let err = both.unlock().err().expect("must reject conflict");
        assert_eq!(
            onboarding::json_error_payload(&err)["error"]["code"],
            "conflicting_passphrase_sources"
        );

        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn capabilities_expose_named_onboarding_discovery_descriptors() {
        let caps = cli_capabilities();
        assert_eq!(caps["onboarding"]["non_interactive"], true);
        let commands = caps["onboarding"]["commands"]
            .as_array()
            .expect("onboarding commands array");
        for expected in [
            "init",
            "serve",
            "node_status",
            "config_set",
            "mesh_status",
            "mesh_share",
            "mesh_records",
            "mesh_bootstrap_add",
            "mesh_bootstrap_remove",
            "client_status",
            "list_requests",
            "reject_join",
            "withdraw_enrollment",
            "create_network",
            "identity_plan",
            "node_invite",
            "client_invite",
            "node_join",
            "node_join_check",
            "node_join_cancel",
            "node_join_status",
            "client_enroll",
            "discard_enrollment",
            "confirm_join",
            "approve_join",
        ] {
            assert!(
                commands.iter().any(|c| c["name"] == expected),
                "missing onboarding capability {expected}"
            );
        }
        let lifecycle = caps["local_lifecycle"]
            .as_array()
            .expect("local_lifecycle array");
        assert!(
            lifecycle
                .iter()
                .any(|c| c["command"] == "client confirm-join")
        );
        assert!(
            lifecycle
                .iter()
                .any(|c| c["command"] == "client node-join-status")
        );
        assert!(
            lifecycle
                .iter()
                .any(|c| c["command"] == "client discard-enrollment")
        );
        assert!(
            lifecycle
                .iter()
                .any(|c| c["command"] == "client identity-plan")
        );
    }

    #[test]
    fn local_origin_and_enroll_target_route_no_web_and_require_gateway() -> Result<()> {
        use vibeface_control::inspection::{Inspection, MeshStatus, NodeStatus};

        let target = "a".repeat(64);
        let other = "b".repeat(64);
        let headless = Inspection {
            status: NodeStatus::Running,
            device_id: target.clone(),
            data_dir: PathBuf::from("/tmp/node1"),
            maintenance_socket: PathBuf::from("/tmp/node1/m.sock"),
            listen: "127.0.0.1:4790".parse()?,
            local_listen: "127.0.0.1:4791".parse()?,
            public_url: "http://127.0.0.1:4790".into(),
            web_enabled: false,
            http_enabled: false,
            version: Some("0.0.1-test".into()),
            write_state: None,
            mesh: MeshStatus {
                enabled: false,
                network: "vibeface".into(),
                records: None,
                neighbors: None,
            },
            peers: Some(vec![]),
            core_version: "0.0.1-test".into(),
            error: None,
        };
        assert_eq!(local_origin_for(&headless), "http://127.0.0.1:4791");

        let mut web = headless.clone();
        web.web_enabled = true;
        assert_eq!(local_origin_for(&web), "http://127.0.0.1:4790");

        let mut ipv6_headless = headless.clone();
        ipv6_headless.local_listen = "[::1]:4791".parse()?;
        assert_eq!(local_origin_for(&ipv6_headless), "http://[::1]:4791");

        // Matching headless local Node routes via loopback local_listen
        assert_eq!(
            resolve_enroll_origin(None, Some(&headless), &target, false)?,
            "http://127.0.0.1:4791"
        );
        // Explicit --url overrides local Node
        assert_eq!(
            resolve_enroll_origin(
                Some("http://127.0.0.1:5000"),
                Some(&headless),
                &other,
                false
            )?,
            "http://127.0.0.1:5000"
        );
        // Mismatched local Node with direct LAN ticket falls back to LAN ("")
        assert_eq!(
            resolve_enroll_origin(None, Some(&headless), &other, true)?,
            ""
        );
        // Mismatched local Node without LAN ticket fails closed
        let err = resolve_enroll_origin(None, Some(&headless), &other, false).unwrap_err();
        assert_eq!(
            onboarding::json_error_payload(&err)["error"]["code"],
            "missing_gateway_url"
        );
        Ok(())
    }

    #[test]
    fn capability_rejects_symlink_and_world_readable_bootstrap_file() -> Result<()> {
        let dir = test_dir("cap-private")?;
        let mut access = base_access(dir.join("client"), true);
        access.data_dir = dir.clone();

        let bootstrap = dir.join("bootstrap.json");
        let payload = serde_json::to_vec(&json!({"capability": "a".repeat(64)}))?;
        privatefs::create_durable(&bootstrap, &payload)?;
        assert_eq!(access.capability()?.as_str(), "a".repeat(64));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&bootstrap, std::fs::Permissions::from_mode(0o644))?;
            assert!(access.capability().is_err());

            let target = dir.join("real-bootstrap.json");
            privatefs::create_durable(&target, &payload)?;
            std::fs::remove_file(&bootstrap)?;
            std::os::unix::fs::symlink(&target, &bootstrap)?;
            assert!(access.capability().is_err());
        }

        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }
    #[test]
    fn cli_capabilities_maps_all_bot_and_ticket_operations() {
        let caps = cli_capabilities();
        let ops = caps["operations"].as_array().unwrap();
        assert_eq!(ops.len(), 21);
        for (method, command, kind) in [
            ("bot_list", "bot list", "read"),
            ("bot_create", "bot create", "write"),
            ("bot_get", "bot get", "read"),
            ("bot_update", "bot update", "write"),
            ("bot_send", "bot send", "write"),
            ("bot_decide", "bot decide", "write"),
            ("bot_import_turn", "bot import-turn", "write"),
            ("bot_import_status", "bot import-status", "read"),
            ("ticket_create", "ticket create", "write"),
            ("ticket_list", "ticket list", "read"),
            ("ticket_get", "ticket get", "read"),
            ("ticket_cancel", "ticket cancel", "write"),
            ("ticket_logs", "ticket logs", "read"),
        ] {
            assert!(
                ops.iter().any(|op| {
                    op["method"] == method && op["command"] == command && op["kind"] == kind
                }),
                "missing capability mapping for {method}"
            );
        }
    }

    #[test]
    fn enrollment_discard_and_invite_target_fail_closed() -> Result<()> {
        let dir = test_dir("enroll-discard")?;
        let client_dir = dir.join("client");
        let key = ClientKey::create(&client_dir, "enroll-discard-passphrase")?;
        assert!(
            Enrollment::discard_finished(&key)
                .unwrap_err()
                .to_string()
                .contains("no saved enrollment")
        );
        let err = Enrollment::invite_target("vibeface1badsecretlink").unwrap_err();
        let serialized = serde_json::to_string(&onboarding::json_error_payload(&err))?;
        assert!(!serialized.contains("vibeface1badsecretlink"));
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
