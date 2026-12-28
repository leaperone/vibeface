use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Parser, Subcommand, ValueEnum};
use reqwest::Url;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{IsTerminal, Read},
    net::{IpAddr, SocketAddr},
    num::{NonZeroU32, NonZeroUsize},
    path::{Path, PathBuf},
    time::Duration,
};
use vibeface_bridge::platform::privatefs;
use vibeface_control::{
    ControlRequest,
    init::{DEFAULT_LISTEN, DEFAULT_LOCAL_LISTEN, InitOptions},
    maintenance::{self, MaintenanceCommand, MaintenanceResponse, SecretString, WalletCommand},
};

mod cli_client;
mod client_lifecycle;
mod desktop_node;
mod logs;
mod manage;
mod mcp;
mod onboarding;
mod service;
mod terminal;
mod trace;
mod tui;
mod update;

const NO_HOME: &str = "no absolute home directory: pass --data-dir or set VIBEFACE_DATA_DIR";
#[derive(Parser)]
#[command(
    name = "vibeface",
    version,
    about = "Personal device network for local coding agents.",
    long_about = "Your coding agents, connected across your own devices.\n\nRun without a command to start this Node in the foreground.\nUse tui to observe it without starting or stopping anything.",
    after_help = "Examples:\n  Start this Node\n    vibeface\n\n  Watch your personal network\n    vibeface tui\n\n  Inspect from a script\n    vibeface status --json\n\n  Set up a Node without a browser\n    vibeface init --json\n    vibeface client --json capabilities\n\n  Get the browser URL\n    vibeface access\n\nUse vibeface <command> --help for command options.",
    styles = terminal::help_styles(),
    args_conflicts_with_subcommands = true
)]
struct Cli {
    /// Node data directory for foreground startup.
    #[arg(long, env = "VIBEFACE_DATA_DIR", value_parser = absolute_path)]
    data_dir: Option<PathBuf>,
    /// Web app directory for foreground startup.
    #[arg(long, env = "VIBEFACE_APP_DIR", value_parser = absolute_path)]
    app_dir: Option<PathBuf>,
    /// Start without the browser interface.
    #[arg(long)]
    no_web: bool,
    #[command(subcommand)]
    command: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// Set up this Node and its network options.
    Init(Box<Init>),
    /// Start this Node in the foreground.
    Serve(Serve),
    /// Show this Node's status and known peers.
    Status(Access),
    /// Show this Node's health checks and the last hour's warnings and errors.
    Health(Access),
    /// Watch Node and peer status in a read-only terminal interface.
    Tui(Tui),
    /// Get the browser URL or control local browser access.
    Access(LocalEntry),
    /// Join your personal network with an invite link.
    Join(Join),
    /// Manage this Node's delivery wallet.
    Wallet(WalletOptions),
    /// Inspect the public mesh or change the Nodes this one joins it through.
    Mesh(MeshOptions),
    /// Call a client method on this Node as its local operator.
    Call(manage::Call),
    /// Change one config.json value after init.
    Config(manage::ConfigOptions),
    /// Show or change this Node's project roots and provider settings.
    Node(manage::NodeOptions),
    /// Configure and check the AI providers on this Node.
    Provider(manage::ProviderOptions),
    /// Manage linear tickets (`create`, `list`, `get`, `cancel`, `logs`).
    Ticket(cli_client::ticket::TicketOptions),
    /// Manage persistent named bots (`list`, `create`, `get`, `update`, `send`, `decide`).
    Bot(cli_client::bot::BotOptions),
    /// Inspect delivery orders and the Nodes that offer delivery.
    Delivery(manage::DeliveryOptions),
    /// Volunteer this Node's relay to the public mesh.
    Relay(manage::RelayOptions),
    /// Manage the personal network as an approved management client.
    Client(manage::ClientOptions),
    /// Stateless chat with a Node agent (writes zero DB rows).
    Chat(cli_client::chat::ChatOptions),
    /// Run the stdio MCP server or manage MCP tokens and OAuth approval codes.
    Mcp(mcp::McpOptions),
    /// Manage the installed user service.
    Service(crate::service::Service),
    /// Check releases and manage the automatic update policy.
    Update(crate::update::Update),
    /// Internal Desktop managed Node provisioning interface.
    #[command(hide = true)]
    DesktopNode(crate::desktop_node::DesktopNode),
    /// Append a structured log record.
    Log(logs::LogRecord),
    /// Read or follow structured Node logs.
    Logs(logs::Logs),
    /// Trace a turn and summarize bottlenecks.
    Trace(trace::Trace),
}

#[derive(Args, Clone, Default)]
struct Init {
    /// Node data directory.
    #[arg(long, env = "VIBEFACE_DATA_DIR", value_parser = data_dir, default_value_os_t = default_data_dir())]
    data_dir: PathBuf,
    /// Address for peer connections (default 127.0.0.1:4790).
    #[arg(long)]
    listen: Option<SocketAddr>,
    /// Address for the local control API (default 127.0.0.1:4791).
    #[arg(long)]
    local_listen: Option<SocketAddr>,
    /// Public browser entry URL.
    #[arg(long)]
    public_url: Option<String>,
    /// Serve --listen over TLS only, from tls-cert.pem and tls-key.pem in the data directory,
    /// first a self-signed pair for --public-url's host; replaced files are served without a
    /// restart.
    #[arg(long, requires = "public_url")]
    tls: bool,
    /// Disable the browser interface.
    #[arg(long)]
    no_web: bool,
    /// Allowed browser origin. Repeat for multiple origins.
    #[arg(long = "allowed-origin")]
    allowed_origins: Vec<String>,
    /// Allowed workspace root. Repeat for multiple roots.
    #[arg(long = "root")]
    roots: Vec<PathBuf>,
    /// Require confirmation for local browser access.
    #[arg(long)]
    no_local_auto_access: bool,
    /// Allow unencrypted LAN access.
    #[arg(long)]
    allow_insecure_lan: bool,
    /// Provider for the coordinating Agent.
    #[arg(long, requires = "workspace", value_parser = manage::parse_provider)]
    manager: Option<vibeface_control::provider::Provider>,
    /// Workspace for the coordinating Agent.
    #[arg(long, requires = "manager")]
    workspace: Option<PathBuf>,
    /// Model name for this provider.
    #[arg(long, requires = "manager")]
    model: Option<String>,
    /// Provider executable override.
    #[arg(long = "bin", value_name = "PROVIDER=PATH", value_parser = provider_bin)]
    bins: Vec<(vibeface_control::provider::Provider, PathBuf)>,
    /// Codex App Server socket path.
    #[arg(long)]
    codex_socket: Option<PathBuf>,
    /// Relay URL. Repeat for multiple relays.
    #[arg(long = "relay", value_name = "URL")]
    relays: Vec<String>,
    /// File with the token a listed --relay asks of this Node. Repeat for each such relay.
    #[arg(long = "relay-token", value_name = "URL=FILE", value_parser = relay_token)]
    relay_tokens: Vec<(String, PathBuf)>,
    /// Address for an embedded relay.
    #[arg(long, value_name = "ADDR")]
    relay_listen: Option<SocketAddr>,
    /// Public URL for the embedded relay.
    #[arg(long, value_name = "URL", requires = "relay_listen")]
    relay_url: Option<String>,
    /// File with a token that admits devices outside this personal network to the embedded
    /// relay; without it or --relay-open, only this network and its invitees.
    #[arg(long, value_name = "FILE", requires = "relay_listen")]
    relay_operator_token: Option<PathBuf>,
    /// Admit any device to the embedded relay; needs --relay-rate and --relay-max-clients.
    #[arg(long, requires = "relay_listen")]
    relay_open: bool,
    /// Bytes a second the embedded relay reads from each connection.
    #[arg(long, value_name = "BYTES", requires = "relay_listen")]
    relay_rate: Option<NonZeroU32>,
    /// Connections from outside this network the embedded relay holds at once.
    #[arg(long, value_name = "N", requires = "relay_listen")]
    relay_max_clients: Option<NonZeroUsize>,
    /// Connections the embedded relay takes from one client address.
    #[arg(long, value_name = "N", requires = "relay_listen")]
    relay_max_clients_per_ip: Option<NonZeroUsize>,
    /// Forward browser sessions to any device, not only this network's Nodes.
    #[arg(long)]
    forward_any: bool,
    /// Browser sessions forwarded at once (default 256).
    #[arg(long, value_name = "N")]
    forward_sessions: Option<usize>,
    /// Browser sessions waiting for a forwarding slot (default 0).
    #[arg(long, value_name = "N")]
    forward_queue: Option<usize>,
    /// Bytes a second each forwarded browser session carries.
    #[arg(long, value_name = "BYTES")]
    forward_rate: Option<NonZeroU32>,
    /// Browser connections one client address holds at once, whatever their target.
    #[arg(long, value_name = "N")]
    forward_per_ip: Option<NonZeroUsize>,
    /// Reverse proxy whose X-Real-IP names the browser's address. Repeat for each proxy.
    #[arg(long = "trusted-proxy", value_name = "IP")]
    trusted_proxies: Vec<IpAddr>,
    /// Stay off the public mesh.
    #[arg(long)]
    no_mesh: bool,
    /// Mesh to join instead of the public one; it starts without the default bootstrap node.
    #[arg(long, value_name = "NAME")]
    mesh_network: Option<String>,
    /// The first Node you know, as its node link from `vibeface mesh share`:
    /// vibeface://node/<device-id>?addr=<host>:<UDP-port>&relay=<URL>. Repeat for more; replaces
    /// the default bootstrap node.
    #[arg(long = "bootstrap", value_name = "LINK")]
    bootstrap: Vec<String>,
    /// Print compact machine-readable JSON.
    #[arg(long)]
    json: bool,
}

impl From<Init> for InitOptions {
    fn from(args: Init) -> Self {
        Self {
            data_dir: args.data_dir,
            listen: args.listen.unwrap_or(DEFAULT_LISTEN),
            local_listen: args.local_listen.unwrap_or(DEFAULT_LOCAL_LISTEN),
            public_url: args.public_url,
            tls: args.tls,
            no_web: args.no_web,
            allowed_origins: args.allowed_origins,
            roots: args.roots,
            no_local_auto_access: args.no_local_auto_access,
            allow_insecure_lan: args.allow_insecure_lan,
            bins: args.bins.into_iter().collect(),
            codex_socket: args.codex_socket,
            relays: args.relays,
            relay_tokens: args.relay_tokens,
            relay_listen: args.relay_listen,
            relay_url: args.relay_url,
            relay_operator_token: args.relay_operator_token,
            relay_open: args.relay_open,
            relay_rate: args.relay_rate,
            relay_max_clients: args.relay_max_clients,
            relay_max_clients_per_ip: args.relay_max_clients_per_ip,
            forward_any: args.forward_any,
            forward_sessions: args.forward_sessions,
            forward_queue: args.forward_queue,
            forward_rate: args.forward_rate,
            forward_per_ip: args.forward_per_ip,
            trusted_proxies: args.trusted_proxies,
            no_mesh: args.no_mesh,
            mesh_network: args.mesh_network,
            bootstrap: args.bootstrap,
            manager: args.manager,
            workspace: args.workspace,
            model: args.model,
        }
    }
}

#[derive(Args)]
struct Serve {
    /// Node data directory.
    #[arg(long, env = "VIBEFACE_DATA_DIR", value_parser = data_dir, default_value_os_t = default_data_dir())]
    data_dir: PathBuf,
    /// Disable the browser interface.
    #[arg(long)]
    no_web: bool,
    /// Web app directory.
    #[arg(long, env = "VIBEFACE_APP_DIR", value_parser = absolute_path)]
    app_dir: Option<PathBuf>,
}

#[derive(Args)]
struct Access {
    /// Initialized Node data directory.
    #[arg(long, env = "VIBEFACE_DATA_DIR", value_parser = data_dir, default_value_os_t = default_data_dir())]
    data_dir: PathBuf,
    /// Print machine-readable JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct Tui {
    /// Initialized Node data directory to observe.
    #[arg(long, env = "VIBEFACE_DATA_DIR", value_parser = data_dir, default_value_os_t = default_data_dir())]
    data_dir: PathBuf,
}

#[derive(Args)]
struct LocalEntry {
    #[command(flatten)]
    access: Access,
    /// Allow local browser access without confirmation.
    #[arg(long, conflicts_with = "disable")]
    enable: bool,
    /// Require confirmation for local browser access.
    #[arg(long)]
    disable: bool,
}

#[derive(Args)]
struct Join {
    /// Invite link from a device in your personal network; `-` reads it from standard input.
    link: String,
    /// Node data directory.
    #[arg(long, env = "VIBEFACE_DATA_DIR", value_parser = data_dir, default_value_os_t = default_data_dir())]
    data_dir: PathBuf,
    /// Name for this device in your network.
    #[arg(long)]
    name: String,
    /// Print compact machine-readable JSON.
    #[arg(long)]
    json: bool,
    /// Start the join through the running local Node and return the current snapshot immediately.
    #[arg(long)]
    no_wait: bool,
    /// Write the confirmation short code atomically to a new owner-only file when confirming.
    #[arg(long)]
    code_output: Option<PathBuf>,
}

#[derive(Args)]
struct WalletOptions {
    /// Node data directory.
    #[arg(long, env = "VIBEFACE_DATA_DIR", value_parser = data_dir, default_value_os_t = default_data_dir())]
    data_dir: PathBuf,
    #[command(subcommand)]
    command: WalletAction,
}

#[derive(Subcommand)]
enum WalletAction {
    /// Run the manually enabled local protected-budget experiment.
    Budget {
        #[command(subcommand)]
        command: WalletBudgetAction,
    },
    /// Show wallet and receiving-key status.
    Status,
    /// Create a wallet using a protected passphrase descriptor.
    Create {
        /// Protected channel holding the wallet passphrase: a file descriptor on Unix, a
        /// handle value on Windows.
        #[arg(long)]
        passphrase_fd: Option<i64>,
    },
    /// Unlock the local wallet.
    Unlock {
        /// Protected channel holding the wallet passphrase: a file descriptor on Unix, a
        /// handle value on Windows.
        #[arg(long)]
        passphrase_fd: Option<i64>,
    },
    /// Lock the local wallet.
    Lock,
    /// Load delivery configuration from a file.
    Configure {
        /// Delivery configuration file.
        file: PathBuf,
    },
    /// Register a receiving key with an explicit intent and gas limit.
    RegisterKey {
        /// Stable intent ID for this key operation.
        #[arg(long)]
        intent_id: String,
        /// Maximum gas for this key operation.
        #[arg(long)]
        gas_cap: String,
    },
    /// Rotate the receiving key.
    RotateKey {
        /// Stable intent ID for this key operation.
        #[arg(long)]
        intent_id: String,
        /// Maximum gas for this key operation.
        #[arg(long)]
        gas_cap: String,
    },
    /// Revoke the receiving key.
    RevokeKey {
        /// Stable intent ID for this key operation.
        #[arg(long)]
        intent_id: String,
        /// Maximum gas for this key operation.
        #[arg(long)]
        gas_cap: String,
    },
    /// Save an encrypted wallet backup.
    Backup {
        /// Destination backup file.
        output: PathBuf,
    },
}

#[derive(Args)]
struct MeshOptions {
    /// Node data directory.
    #[arg(long, env = "VIBEFACE_DATA_DIR", value_parser = data_dir, default_value_os_t = default_data_dir())]
    data_dir: PathBuf,
    #[command(subcommand)]
    command: MeshAction,
}

#[derive(Subcommand)]
enum MeshAction {
    /// Show whether the mesh is on, its records and neighbors, and this Node's record.
    Status {
        /// Print machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// List the records this Node holds, most recently seen first.
    Records {
        /// Only Nodes offering this role.
        #[arg(long, value_enum)]
        role: Option<MeshRole>,
        /// Maximum number of records to show.
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Print machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Change the Nodes this one joins the mesh through first.
    Bootstrap {
        /// Print the effective bootstrap list and whether the running Node applied it.
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        command: BootstrapAction,
    },
    /// Print this running Node's node link, for another Node's --bootstrap.
    Share {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum BootstrapAction {
    /// Add bootstrap nodes, each a node link
    /// vibeface://node/<device-id>?addr=<host>:<UDP-port>&relay=<URL>.
    Add {
        #[arg(required = true, value_name = "LINK")]
        nodes: Vec<String>,
    },
    /// Remove bootstrap nodes by node link or device ID.
    Remove {
        #[arg(required = true, value_name = "LINK|DEVICE_ID")]
        nodes: Vec<String>,
    },
}

#[derive(Clone, Copy, ValueEnum, Serialize)]
#[serde(rename_all = "snake_case")]
enum MeshRole {
    Relay,
    Gateway,
    Service,
}

#[derive(Subcommand)]
enum WalletBudgetAction {
    /// Lock one exact local test-token deposit for a fixed Provider; retry the same UUID.
    Open {
        #[arg(long)]
        intent_id: String,
        #[arg(long)]
        payee: String,
        #[arg(long)]
        provider_peer: String,
        #[arg(long)]
        deposit: String,
        #[arg(long)]
        gas_cap: String,
    },
    /// Allocate up to two already confirmed/proved windows in one irreversible batch.
    Reserve {
        #[arg(long)]
        budget_id: String,
        #[arg(long, required = true, num_args = 1..=2)]
        order_ids: Vec<String>,
        #[arg(long)]
        intent_id: String,
    },
    /// Authorize the fixed Provider to batch its ready Holds and durable reveals.
    Flush {
        #[arg(long)]
        budget_id: String,
    },
    /// Withdraw cumulative earned funds to the immutable payee.
    Withdraw {
        #[arg(long)]
        budget_id: String,
        #[arg(long)]
        intent_id: String,
    },
    /// Stop new allocations without reclaiming any live rights.
    Close {
        #[arg(long)]
        budget_id: String,
        #[arg(long)]
        intent_id: String,
    },
    /// Refund free and expired allocations; each window is ORDER_ID:INDEX.
    Refund {
        #[arg(long)]
        budget_id: String,
        #[arg(long)]
        intent_id: String,
        #[arg(long, num_args = 0..=2)]
        windows: Vec<String>,
    },
    /// Read confirmed accounting and redacted durable claim status, even while locked/off.
    Status {
        #[arg(long)]
        budget_id: Option<String>,
    },
}

#[derive(Args)]
struct LocalNode {
    /// Node data directory.
    #[arg(long, env = "VIBEFACE_DATA_DIR", value_parser = data_dir, default_value_os_t = default_data_dir())]
    data_dir: PathBuf,
    /// Local Node URL. Only loopback addresses are accepted.
    #[arg(long, env = "VIBEFACE_TRIAGE_URL")]
    node_url: Option<String>,
}

#[derive(Debug)]
struct CliExitCode(u8);

impl std::fmt::Display for CliExitCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "child exited with status {}", self.0)
    }
}

impl std::error::Error for CliExitCode {}

impl Cli {
    fn is_json(&self) -> bool {
        match &self.command {
            Some(Action::Init(options)) => options.json,
            Some(Action::Config(options)) => options.json,
            Some(Action::Status(options) | Action::Health(options)) => options.json,
            Some(Action::Access(options)) => options.access.json,
            Some(Action::Join(options)) => options.json,
            Some(Action::Mesh(options)) => matches!(
                options.command,
                MeshAction::Status { json: true }
                    | MeshAction::Records { json: true, .. }
                    | MeshAction::Bootstrap { json: true, .. }
                    | MeshAction::Share { json: true }
            ),
            Some(Action::Node(options)) => options.json,
            Some(Action::Client(options)) => options.access.json,
            Some(Action::Ticket(options)) => options.client.json,
            Some(Action::Bot(options)) => options.client.json,
            Some(Action::Chat(options)) => options.client.json,
            Some(Action::Mcp(options)) => options.client.json,
            _ => false,
        }
    }
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            if matches!(
                error.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) || !onboarding::argv_requests_json()
            {
                error.exit();
            }
            let payload = onboarding::json_clap_error_payload(&error);
            eprintln!("{}", serde_json::to_string(&payload).unwrap_or_default());
            return std::process::ExitCode::from(2);
        }
    };
    let json_mode = cli.is_json();
    match run_cli(cli).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            if let Some(exit) = error.downcast_ref::<CliExitCode>() {
                return std::process::ExitCode::from(exit.0);
            }
            if json_mode {
                let payload = onboarding::json_error_payload(&error);
                eprintln!("{}", serde_json::to_string(&payload).unwrap_or_default());
            } else {
                eprintln!("Error: {error:?}");
            }
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run_cli(cli: Cli) -> Result<()> {
    match cli.command {
        None => {
            let data_dir = data_dir_or_home(cli.data_dir)?;
            exec_core(&data_dir, cli.no_web, cli.app_dir.as_deref())
        }
        Some(Action::Serve(options)) => exec_core(
            &options.data_dir,
            options.no_web,
            options.app_dir.as_deref(),
        ),
        Some(Action::Init(options)) => init_node(*options).await,
        Some(Action::Status(options)) => status(options).await,
        Some(Action::Health(options)) => health(options).await,
        Some(Action::Tui(options)) => tui::run(options.data_dir).await,
        Some(Action::Access(options)) => access(options).await,
        Some(Action::Join(options)) => join(options).await,
        Some(Action::Wallet(options)) => wallet(options).await,
        Some(Action::Mesh(options)) => mesh(options).await,
        Some(Action::Call(options)) => manage::call(options).await,
        Some(Action::Config(options)) => manage::config(options).await,
        Some(Action::Node(options)) => manage::node(options).await,
        Some(Action::Provider(options)) => manage::provider(options).await,
        Some(Action::Ticket(options)) => cli_client::ticket::run(options).await,
        Some(Action::Bot(options)) => cli_client::bot::run(options).await,
        Some(Action::Delivery(options)) => manage::delivery(options).await,
        Some(Action::Relay(options)) => manage::relay(options).await,
        Some(Action::Client(options)) => manage::client(options).await,
        Some(Action::Chat(options)) => cli_client::chat::run(options).await,
        Some(Action::Mcp(options)) => mcp::run(options).await,
        Some(Action::Log(options)) => logs::log_record(options).await,
        Some(Action::Logs(options)) => logs::logs(options).await,
        Some(Action::Trace(options)) => trace::trace(options).await,
        Some(Action::Service(options)) => crate::service::run(options).await,
        Some(Action::Update(options)) => crate::update::run(options).await,
        Some(Action::DesktopNode(options)) => crate::desktop_node::run(options).await,
    }
}

#[cfg(any(target_os = "macos", test))]
fn choose_core_app_dir(
    no_web: bool,
    explicit_app_dir: Option<&Path>,
    service_web_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    explicit_app_dir
        .map(Path::to_path_buf)
        .or_else(|| (!no_web).then_some(service_web_dir).flatten())
}

fn exec_core(data_dir: &Path, no_web: bool, app_dir: Option<&Path>) -> Result<()> {
    let original = core_binary()?;
    #[cfg(target_os = "macos")]
    let (binary, resolved_app_dir) = {
        let service = update::macos::service_core(&original)?;
        (
            service.binary,
            choose_core_app_dir(no_web, app_dir, service.web_dir),
        )
    };
    #[cfg(not(target_os = "macos"))]
    let (binary, resolved_app_dir) = (original, app_dir.map(Path::to_path_buf));
    let mut args = vec![std::ffi::OsStr::new("--data-dir"), data_dir.as_os_str()];
    if no_web {
        args.push(std::ffi::OsStr::new("--no-web"));
    }
    if let Some(dir) = resolved_app_dir.as_deref() {
        args.push(std::ffi::OsStr::new("--app-dir"));
        args.push(dir.as_os_str());
    }
    #[cfg(unix)]
    {
        Err(vibeface_bridge::platform::program::become_program(
            &binary, &args,
        ))
        .context("run vibeface-core")
    }
    #[cfg(windows)]
    {
        let mut child = std::process::Command::new(binary)
            .args(args)
            .arg("--desktop-parent-stdin")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .context("run vibeface-core")?;
        // Child::wait closes child.stdin. Hold the writer separately so only CLI exit sends EOF.
        let lifetime = child.stdin.take().context("Core lifetime pipe")?;
        let status = child.wait().context("wait for vibeface-core");
        drop(lifetime);
        std::process::exit(status?.code().unwrap_or(1));
    }
}

fn core_binary() -> Result<PathBuf> {
    vibeface_control::sibling_core(&std::env::current_exe()?)
}

async fn control(request: ControlRequest) -> Result<Value> {
    vibeface_control::request(&core_binary()?, &request).await
}

async fn inspect_node(data_dir: &Path) -> Result<vibeface_control::inspection::Inspection> {
    vibeface_control::inspection::inspect(&core_binary()?, data_dir).await
}

async fn inspect_socket(data_dir: &Path) -> Result<PathBuf> {
    Ok(inspect_node(data_dir).await?.maintenance_socket)
}

async fn status(options: Access) -> Result<()> {
    let inspected = inspect_node(&options.data_dir).await?;
    let mut result = serde_json::to_value(&inspected)?;
    result["cli_version"] = json!(env!("CARGO_PKG_VERSION"));
    if options.json {
        println!("{}", serde_json::to_string(&result)?);
    } else if std::io::stdout().is_terminal() {
        terminal::print_status(&terminal::NodeStatus::from(inspected.clone()))?;
    } else {
        use terminal::{Label, PeerDisplay};
        println!(
            "Peer ID: {}\nStatus: {}\nListen: {}\nData: {}",
            inspected.device_id,
            inspected.status.label().to_ascii_lowercase(),
            inspected.listen,
            inspected.data_dir.display()
        );
        println!(
            "Version: {}",
            inspected
                .version
                .as_deref()
                .unwrap_or(&inspected.core_version)
        );
        println!(
            "Web: {}",
            if inspected.web_enabled {
                "enabled"
            } else {
                "disabled"
            }
        );
        if let Some(state) = inspected.write_state {
            println!("Writes: {}", state.as_str());
        }
        if let Some(mesh) = terminal::mesh_summary(&inspected.mesh) {
            println!("Mesh: {mesh}");
        }
        for peer in inspected.peers.iter().flatten() {
            println!(
                "Peer: {} ({}) {}, {}, {}, {}",
                peer.name,
                peer.device_id,
                peer.reachability(),
                peer.path_label(),
                peer.rtt(),
                plain_sync_description(peer.synced_ms, now_ms())
            );
        }
        if let Some(error) = &inspected.error {
            println!("Detail: {error}");
        }
    }
    ensure!(
        inspected.status == vibeface_control::inspection::NodeStatus::Running,
        "node is not reachable through its private maintenance socket"
    );
    Ok(())
}

async fn health(options: Access) -> Result<()> {
    let socket = inspect_socket(&options.data_dir).await?;
    let health = maintenance::request(&socket, MaintenanceCommand::Health)
        .await?
        .client_result()?;
    if options.json {
        println!("{}", serde_json::to_string(&health)?);
        return Ok(());
    }
    let now = now_ms();
    let ago = |at: &Value| {
        at.as_i64().map_or("not yet".into(), |at| {
            format!("{}s ago", now.saturating_sub(at).max(0) / 1000)
        })
    };
    println!("Checked: {}", ago(&health["checked_at_ms"]));
    let problems = health["problems"].as_array().cloned().unwrap_or_default();
    if problems.is_empty() {
        println!("Problems: none");
    }
    for problem in &problems {
        let on = problem["device"]
            .as_str()
            .map(|device| format!(" on {device}"))
            .unwrap_or_default();
        println!(
            "Problem: {} {}{on} since {}: {}",
            problem["check"].as_str().unwrap_or_default(),
            problem["subject"].as_str().unwrap_or_default(),
            ago(&problem["since_ms"]),
            problem["detail"].as_str().unwrap_or_default()
        );
    }
    for level in ["error", "warn"] {
        for (event, count) in health["last_hour"][level].as_object().into_iter().flatten() {
            println!("Last hour: {level} {event} x{count}");
        }
    }
    Ok(())
}

fn plain_sync_description(synced_ms: Option<i64>, now_ms: i64) -> String {
    synced_ms.map_or("never synced".into(), |at| {
        format!("synced {}s ago", now_ms.saturating_sub(at).max(0) / 1000)
    })
}

async fn mesh(options: MeshOptions) -> Result<()> {
    let operation = match &options.command {
        MeshAction::Share { json } => {
            let shared = manage::operator(&options.data_dir, "share_link", json!({})).await?;
            if *json {
                return onboarding::print_json(&shared, true);
            }
            println!("{}", shared["link"].as_str().unwrap_or_default());
            return Ok(());
        }
        MeshAction::Status { .. } => json!({"op":"status"}),
        MeshAction::Records { role, limit, .. } => {
            json!({"op":"records","role":role,"limit":limit})
        }
        MeshAction::Bootstrap {
            command: BootstrapAction::Add { nodes },
            ..
        } => json!({"op":"bootstrap","add":nodes}),
        MeshAction::Bootstrap {
            command: BootstrapAction::Remove { nodes },
            ..
        } => json!({"op":"bootstrap","remove":nodes}),
    };
    let result = control(ControlRequest::Mesh {
        data_dir: options.data_dir.clone(),
        operation,
    })
    .await?;
    match options.command {
        MeshAction::Status { json: true }
        | MeshAction::Records { json: true, .. }
        | MeshAction::Bootstrap { json: true, .. } => {
            println!("{}", serde_json::to_string(&result)?);
        }
        MeshAction::Status { json: false } => {
            println!(
                "Mesh: {} ({})",
                if result["enabled"] == true {
                    "on"
                } else {
                    "off"
                },
                result["network"].as_str().unwrap_or_default()
            );
            println!("Records: {}", result["records"]);
            match result["neighbors"].as_u64() {
                Some(neighbors) => println!("Neighbors: {neighbors}"),
                None => println!("Neighbors: - (discovery inactive)"),
            }
            for relay in result["home_relays"].as_array().into_iter().flatten() {
                let state = if relay["connected"] == true {
                    "connected"
                } else {
                    "disconnected"
                };
                println!(
                    "Relay: {} ({state})",
                    relay["url"].as_str().unwrap_or_default()
                );
            }
            for node in result["bootstrap"].as_array().into_iter().flatten() {
                println!("Bootstrap: {}", node.as_str().unwrap_or_default());
            }
            match result["own"].as_object() {
                Some(_) => println!("Own record: {}", terminal::mesh_record(&result["own"])),
                None => println!("Own record: none yet"),
            }
        }
        MeshAction::Records { json: false, .. } => {
            let now = now_ms();
            for entry in result["records"].as_array().into_iter().flatten() {
                let seen = now.saturating_sub(entry["last_seen_ms"].as_i64().unwrap_or(now)) / 1000;
                println!(
                    "{} {} seen {seen}s ago",
                    terminal::mesh_record(&entry["record"]),
                    if entry["online"] == true {
                        "online"
                    } else {
                        "expired"
                    },
                );
            }
            let shown = result["records"].as_array().map_or(0, Vec::len);
            if result["total"]
                .as_u64()
                .is_some_and(|total| total > shown as u64)
            {
                println!(
                    "{shown} of {} records shown; use --limit for more",
                    result["total"]
                );
            }
        }
        MeshAction::Share { .. } => unreachable!("answered by the running Node above"),
        MeshAction::Bootstrap { .. } => {
            for node in result["bootstrap"].as_array().into_iter().flatten() {
                println!("{}", node.as_str().unwrap_or_default());
            }
            if result["running"] != true {
                println!("Saved; the Node joins through these when it starts.");
            }
        }
    }
    Ok(())
}

async fn access(options: LocalEntry) -> Result<()> {
    if options.enable || options.disable {
        let result = control(ControlRequest::SetLocalAccess {
            data_dir: options.access.data_dir.clone(),
            enabled: options.enable,
        })
        .await?;
        let running = result["running"].as_bool().unwrap_or(true);
        if options.disable || !running {
            let state = if options.enable { "on" } else { "off" };
            let note = if running {
                ""
            } else {
                "; the node applies it when it starts"
            };
            println!("local browser access without confirmation is {state}{note}");
            return Ok(());
        }
    }
    let result = control(ControlRequest::Access {
        data_dir: options.access.data_dir.clone(),
        json: options.access.json,
    })
    .await?;
    if options.access.json {
        let mut output = json!({
            "url": result["url"],
            "device_id": result["device_id"],
        });
        if result["local"] == true {
            output["local"] = Value::Bool(true);
        } else {
            if let Some(capability) = result["capability"].as_str() {
                output["capability"] = json!(capability);
            }
            if let Some(url) = output["url"].as_str() {
                let mut url = Url::parse(url).context("core returned an invalid access URL")?;
                url.set_fragment(None);
                output["url"] = json!(url.origin().ascii_serialization());
            }
        }
        println!("{}", serde_json::to_string(&output)?);
    } else {
        println!("{}", result["url"].as_str().unwrap_or_default());
    }
    Ok(())
}

async fn init_node(options: Init) -> Result<()> {
    let json = options.json;
    let data_dir = options.data_dir.clone();
    if onboarding::is_already_initialized_node(&data_dir) {
        onboarding::check_init_conflicts(&data_dir, &options)?;
        let inspected = inspect_node(&data_dir).await?;
        return emit_init_result("already_initialized", &inspected, json);
    }
    let result = match control(ControlRequest::Init {
        options: Box::new(options.clone().into()),
    })
    .await
    {
        Ok(result) => result,
        Err(error)
            if format!("{error:#}").contains("node already initialized")
                && onboarding::is_already_initialized_node(&data_dir) =>
        {
            onboarding::check_init_conflicts(&data_dir, &options)?;
            let inspected = inspect_node(&data_dir).await?;
            return emit_init_result("already_initialized", &inspected, json);
        }
        Err(error) => return Err(error),
    };
    if json {
        let inspected = inspect_node(&data_dir).await?;
        return emit_init_result("initialized", &inspected, true);
    }
    println!("Vibeface 已就绪");
    if let Some(open) = result["open"].as_str() {
        println!("打开 {open}");
    }
    let mesh = &result["mesh"];
    if mesh["enabled"] == true {
        println!(
            "全网: 开启（{}，bootstrap 节点 {} 个；--no-mesh 可关闭）",
            mesh["network"].as_str().unwrap_or_default(),
            mesh["bootstrap"].as_array().map_or(0, Vec::len)
        );
    } else {
        println!("全网: 关闭");
    }
    Ok(())
}

fn emit_init_result(
    disposition: &str,
    inspected: &vibeface_control::inspection::Inspection,
    json: bool,
) -> Result<()> {
    let payload = onboarding::init_json_payload(disposition, inspected);
    if json {
        return onboarding::print_json(&payload, true);
    }
    if disposition == "already_initialized" {
        println!("Vibeface 已初始化，已保留现有配置");
    } else {
        println!("Vibeface 已就绪");
    }
    if let Some(open) = payload["open"].as_str() {
        println!("打开 {open}");
    }
    if inspected.mesh.enabled {
        println!("全网: 开启（{}）", inspected.mesh.network);
    } else {
        println!("全网: 关闭");
    }
    Ok(())
}

async fn join(options: Join) -> Result<()> {
    onboarding::ensure_valid_join_name(&options.name)?;
    if let Some(path) = options.code_output.as_deref() {
        onboarding::ensure_new_private_output_target(path, "code output file")?;
    }
    if options.json && !options.no_wait && options.code_output.is_none() {
        return Err(onboarding::MachineError::non_interactive_join_requires_code_channel().into());
    }
    let link = onboarding::read_bounded_invite(options.link, !(options.json || options.no_wait))?;
    let data_dir = options.data_dir.clone();
    let running = match inspect_node(&data_dir).await?.status {
        vibeface_control::inspection::NodeStatus::Running => true,
        vibeface_control::inspection::NodeStatus::Stopped => false,
        vibeface_control::inspection::NodeStatus::Unavailable => {
            bail!("Node inspection is unavailable; refusing offline join")
        }
    };
    if !running {
        if options.no_wait {
            return Err(onboarding::MachineError::node_not_running(
                "vibeface join --no-wait requires a running local Node",
            )
            .into());
        }
        if options.json {
            return Err(onboarding::MachineError::node_not_running(
                "vibeface join --json requires a running local Node",
            )
            .into());
        }
        if options.code_output.is_some() {
            return Err(onboarding::MachineError::node_not_running(
                "vibeface join --code-output requires a running local Node",
            )
            .into());
        }
        let result = control(ControlRequest::Join {
            data_dir: data_dir.clone(),
            link: link.to_string(),
            name: options.name.clone(),
        })
        .await?;
        match result["status"].as_str() {
            Some("joined") => {
                println!("已加入。运行 vibeface 后就能连接。");
                Ok(())
            }
            Some("waiting" | "confirming") => {
                join_through_running_node(
                    &data_dir,
                    &link,
                    &options.name,
                    options.json,
                    options.no_wait,
                    options.code_output.as_deref(),
                )
                .await
            }
            Some("failed") => bail!(join_failure_text(
                result["reason"].as_str().unwrap_or_default()
            )),
            Some("cancelled") => bail!("这次加入已在这台电脑的网页上取消。"),
            _ => {
                println!("{}", serde_json::to_string(&result)?);
                Ok(())
            }
        }
    } else {
        join_through_running_node(
            &data_dir,
            &link,
            &options.name,
            options.json,
            options.no_wait,
            options.code_output.as_deref(),
        )
        .await
    }
}

async fn join_through_running_node(
    data_dir: &Path,
    link: &str,
    name: &str,
    json: bool,
    no_wait: bool,
    code_output: Option<&Path>,
) -> Result<()> {
    let socket = inspect_socket(data_dir).await?;
    let join_id = vibeface_client::invitation_request_id(link)?;
    let mut shown = None;
    let mut unreachable = 0;
    let mut code_written = false;
    loop {
        let response = match maintenance::request(
            &socket,
            MaintenanceCommand::Join {
                link: link.to_owned(),
                name: name.to_owned(),
            },
        )
        .await
        {
            Ok(response) => response,
            Err(error) if error.downcast_ref::<maintenance::Busy>().is_some() => {
                if json {
                    return Err(error);
                }
                bail!("Vibeface 正在更新。等它重新启动后，再运行同一条命令。");
            }
            Err(error) if error.downcast_ref::<maintenance::Refused>().is_some() => {
                if json {
                    return Err(error);
                }
                bail!(join_failure_text(&error.to_string()));
            }
            Err(error) => {
                if no_wait {
                    return Err(error).context("cannot reach the running local Node");
                }
                unreachable += 1;
                if unreachable < 5 {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
                if json {
                    return Err(error).context("cannot reach the running local Node");
                }
                bail!(
                    "连不上正在运行的 Vibeface（{error}）。\n加入可能还在进行：确认它在运行后，再运行同一条命令，会接着上次的请求，不会重复提交。"
                );
            }
        };
        unreachable = 0;
        let MaintenanceResponse::Join {
            health,
            join: status,
        } = response
        else {
            bail!("node returned an invalid join response");
        };
        let mut snapshot = serde_json::to_value(&status)?;
        if let Some(obj) = snapshot.as_object_mut() {
            obj.insert("device_id".to_owned(), json!(health.device_id));
            obj.insert("join_id".to_owned(), json!(join_id));
        }
        if let maintenance::NodeJoin::Confirming { code, .. } = &status
            && let Some(path) = code_output
            && !code_written
        {
            onboarding::write_new_private_secret(path, code, "code output file")?;
            code_written = true;
        }
        if code_output.is_some()
            && matches!(status, maintenance::NodeJoin::Confirming { .. })
            && let Some(obj) = snapshot.as_object_mut()
        {
            obj.remove("code");
            obj.insert("code_saved".to_owned(), Value::Bool(true));
        }
        if no_wait {
            return match status {
                maintenance::NodeJoin::Waiting
                | maintenance::NodeJoin::Confirming { .. }
                | maintenance::NodeJoin::Joined => {
                    if json {
                        onboarding::print_json(&snapshot, true)
                    } else {
                        match &status {
                            maintenance::NodeJoin::Waiting => {
                                println!("已提交加入请求，等待管理设备批准。")
                            }
                            maintenance::NodeJoin::Confirming { code, admin } => {
                                if code_output.is_some() {
                                    println!(
                                        "安全码已保存到私有文件。在「{admin}」上比对一致后允许。"
                                    );
                                } else {
                                    println!("安全码：{code}。在「{admin}」上比对一致后允许。");
                                }
                            }
                            maintenance::NodeJoin::Joined => {
                                println!("已加入。这台电脑的 Vibeface 已开始同步，不用重启。")
                            }
                            _ => unreachable!(),
                        }
                        Ok(())
                    }
                }
                maintenance::NodeJoin::Failed { reason } => {
                    if json {
                        bail!("{}", onboarding::sanitize_error_message(&reason))
                    }
                    bail!(join_failure_text(&reason))
                }
                maintenance::NodeJoin::Cancelled => {
                    if json {
                        bail!("join was cancelled")
                    }
                    bail!("这次加入已在这台电脑的网页上取消。")
                }
            };
        }
        let state = snapshot["status"].as_str().unwrap_or_default();
        if json {
            match status {
                maintenance::NodeJoin::Joined => {
                    return onboarding::print_json(&snapshot, true);
                }
                maintenance::NodeJoin::Failed { reason } => {
                    bail!("{}", onboarding::sanitize_error_message(&reason))
                }
                maintenance::NodeJoin::Cancelled => bail!("join was cancelled"),
                maintenance::NodeJoin::Waiting | maintenance::NodeJoin::Confirming { .. } => {}
            }
        } else if shown.as_ref() != Some(&snapshot) {
            match &status {
                maintenance::NodeJoin::Waiting => println!("已提交加入请求，等待管理设备批准。"),
                maintenance::NodeJoin::Confirming { code, admin } => {
                    if code_output.is_some() {
                        println!("安全码已保存到私有文件。在「{admin}」上比对一致后允许。");
                    } else {
                        println!("安全码：{code}。在「{admin}」上比对一致后允许。");
                    }
                }
                maintenance::NodeJoin::Joined => {
                    println!("已加入。这台电脑的 Vibeface 已开始同步，不用重启。");
                    return Ok(());
                }
                maintenance::NodeJoin::Failed { reason } => bail!(join_failure_text(reason)),
                maintenance::NodeJoin::Cancelled => bail!("这次加入已在这台电脑的网页上取消。"),
            }
            shown = Some(snapshot.clone());
        }
        if state != "waiting" && state != "confirming" {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn join_failure_text(reason: &str) -> String {
    const TABLE: [(&str, &str); 10] = [
        (
            "already been used",
            "这条加入链接已经用过了。在管理设备上点“添加设备”重新生成，再运行新命令。",
        ),
        (
            "expired",
            "这条加入链接已过期。在管理设备上点“添加设备”重新生成，再运行新命令。",
        ),
        (
            "Rejected",
            "管理设备拒绝了这次加入。确认是自己的电脑后，在管理设备上重新生成链接再试。",
        ),
        (
            "Withdrawn",
            "这次加入已撤回。在管理设备上重新生成链接再试。",
        ),
        (
            "approval timed out",
            "等了很久也没有批准。在管理设备上重新生成链接再试。",
        ),
        (
            "already belongs to a personal network",
            "这台电脑已经在一个网络里了，不用再加入。",
        ),
        (
            "another join is already running",
            "这台电脑正在它的网页上加入。在网页上完成，或先在网页上取消。",
        ),
        (
            "another join is in progress",
            "这条链接上次用的是另一个名字。用上次的 --name 重新运行，会接着等批准。",
        ),
        (
            "invite link",
            "这不是有效的加入链接。到管理设备的“添加设备”重新复制。",
        ),
        (
            "Vibeface ticket",
            "这不是有效的加入链接。到管理设备的“添加设备”重新复制。",
        ),
    ];
    TABLE.iter().find(|(pattern, _)| reason.contains(pattern)).map_or_else(|| format!("没能加入：{reason}\n检查网络后再运行同一条命令，会接着上次的请求，不会重复提交。"), |(_, text)| (*text).to_owned())
}

async fn wallet(options: WalletOptions) -> Result<()> {
    let dir = options.data_dir.clone();
    match options.command {
        WalletAction::Budget { command } => wallet_budget(&dir, command).await,
        WalletAction::Status => wallet_request(&dir, WalletCommand::Status).await,
        WalletAction::Create { passphrase_fd } => {
            wallet_request(
                &dir,
                WalletCommand::Create {
                    passphrase: read_wallet_passphrase(passphrase_fd)?,
                },
            )
            .await
        }
        WalletAction::Unlock { passphrase_fd } => {
            wallet_request(
                &dir,
                WalletCommand::Unlock {
                    passphrase: read_wallet_passphrase(passphrase_fd)?,
                },
            )
            .await
        }
        WalletAction::Lock => wallet_request(&dir, WalletCommand::Lock).await,
        WalletAction::Configure { file } => {
            let bytes = read_bounded_local(&file, 16 * 1024)?;
            let config: Value =
                serde_json::from_slice(&bytes).context("invalid delivery configuration")?;
            let socket = inspect_socket(&dir).await?;
            let result =
                maintenance::request(&socket, MaintenanceCommand::DeliveryConfig(config)).await?;
            ensure!(
                matches!(result, MaintenanceResponse::Applied(_)),
                "Node returned an invalid delivery configuration result"
            );
            println!("Delivery settings applied.");
            Ok(())
        }
        WalletAction::RegisterKey { intent_id, gas_cap } => {
            key_operation(&dir, "register", intent_id, gas_cap).await
        }
        WalletAction::RotateKey { intent_id, gas_cap } => {
            key_operation(&dir, "rotate", intent_id, gas_cap).await
        }
        WalletAction::RevokeKey { intent_id, gas_cap } => {
            key_operation(&dir, "revoke", intent_id, gas_cap).await
        }
        WalletAction::Backup { output } => {
            let result = control(ControlRequest::Wallet {
                data_dir: dir.clone(),
                operation: json!({"op":"backup","output":output}),
            })
            .await?;
            println!("{}", serde_json::to_string(&result)?);
            Ok(())
        }
    }
}

async fn wallet_budget(dir: &Path, command: WalletBudgetAction) -> Result<()> {
    let command = match command {
        WalletBudgetAction::Open {
            intent_id,
            payee,
            provider_peer,
            deposit,
            gas_cap,
        } => {
            json!({"op":"open","intent_id":intent_id,"payee":payee,"provider_peer":provider_peer,"deposit":deposit,"gas_cap":gas_cap})
        }
        WalletBudgetAction::Reserve {
            budget_id,
            order_ids,
            intent_id,
        } => {
            json!({"op":"reserve","budget_id":budget_id,"order_ids":order_ids,"intent_id":intent_id})
        }
        WalletBudgetAction::Flush { budget_id } => json!({"op":"flush","budget_id":budget_id}),
        WalletBudgetAction::Withdraw {
            budget_id,
            intent_id,
        } => json!({"op":"withdraw","budget_id":budget_id,"intent_id":intent_id}),
        WalletBudgetAction::Close {
            budget_id,
            intent_id,
        } => json!({"op":"close","budget_id":budget_id,"intent_id":intent_id}),
        WalletBudgetAction::Refund {
            budget_id,
            windows,
            intent_id,
        } => {
            let windows = windows
                .into_iter()
                .map(|value| -> Result<Value> {
                    let (order_id, index) = value
                        .split_once(':')
                        .context("window must be ORDER_ID:INDEX")?;
                    ensure!(
                        order_id.len() == 64
                            && order_id
                                .bytes()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                        "invalid window order id"
                    );
                    let index: u16 = index.parse()?;
                    ensure!(index < 2, "window index must be 0 or 1");
                    Ok(json!({"order_id":order_id,"index":index}))
                })
                .collect::<Result<Vec<_>>>()?;
            json!({"op":"refund","budget_id":budget_id,"windows":windows,"intent_id":intent_id})
        }
        WalletBudgetAction::Status { budget_id } => json!({"op":"status","budget_id":budget_id}),
    };
    let socket = inspect_socket(dir).await?;
    let response =
        maintenance::request(&socket, MaintenanceCommand::DeliveryBudget(command)).await?;
    let MaintenanceResponse::Delivery {
        delivery: value, ..
    } = response
    else {
        bail!("Node returned no protected budget result");
    };
    println!("{}", serde_json::to_string(&value)?);
    Ok(())
}

async fn wallet_request(dir: &Path, command: WalletCommand) -> Result<()> {
    let socket = inspect_socket(dir).await?;
    let response =
        maintenance::request(&socket, MaintenanceCommand::DeliveryWallet(command)).await?;
    let MaintenanceResponse::Wallet { wallet, .. } = response else {
        bail!("Node returned an invalid wallet result");
    };
    println!("{}", serde_json::to_string(&wallet)?);
    Ok(())
}

async fn key_operation(dir: &Path, action: &str, intent_id: String, gas_cap: String) -> Result<()> {
    let socket = inspect_socket(dir).await?;
    let response = maintenance::request(
        &socket,
        MaintenanceCommand::DeliveryKeyOperation {
            action: json!(action),
            intent_id,
            gas_cap,
        },
    )
    .await?;
    let MaintenanceResponse::Delivery { delivery, .. } = response else {
        bail!("Node returned an invalid key-operation result");
    };
    println!("{}", serde_json::to_string(&delivery)?);
    Ok(())
}

fn read_bounded_local(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let file = fs::File::open(path)?;
    ensure!(
        file.metadata()?.is_file() && file.metadata()?.len() <= limit,
        "local delivery input is not a bounded regular file"
    );
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "local delivery input exceeds its limit"
    );
    Ok(bytes)
}

/// The value a caller would pass to `--passphrase-fd` to hand `file` over.
#[cfg(test)]
#[allow(dead_code)]
fn handed_over_reference(file: &fs::File) -> i64 {
    #[cfg(unix)]
    {
        std::os::fd::AsRawFd::as_raw_fd(file) as i64
    }
    #[cfg(windows)]
    {
        std::os::windows::io::AsRawHandle::as_raw_handle(file) as i64
    }
}

/// A file holding the same bytes as `path` that accounts other than this one can read.
#[cfg(test)]
#[allow(dead_code)]
fn widely_readable_file(path: &Path) -> Result<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o644))?;
        Ok(path.to_owned())
    }
    #[cfg(windows)]
    {
        // Windows carries access in a list that only its own calls can widen, so a file every
        // account on the machine may read is borrowed from the system instead.
        let _ = path;
        let root = std::env::var_os("SystemRoot").context("SystemRoot is required")?;
        let shared = PathBuf::from(root).join("System32\\drivers\\etc\\hosts");
        ensure!(shared.is_file(), "a widely readable file is required");
        Ok(shared)
    }
}

fn read_wallet_passphrase(handed_over: Option<i64>) -> Result<SecretString> {
    read_secret(
        handed_over,
        "Delivery wallet passphrase",
        "wallet passphrase",
        false,
    )
}

/// A passphrase from a protected channel or the terminal; `confirm` asks twice for a new one.
pub(crate) fn read_passphrase(
    handed_over: Option<i64>,
    label: &str,
    confirm: bool,
) -> Result<SecretString> {
    let mut prompt = label.to_owned();
    prompt[..1].make_ascii_uppercase();
    read_secret(handed_over, &prompt, label, confirm)
}

fn read_secret(
    handed_over: Option<i64>,
    prompt: &str,
    label: &str,
    confirm: bool,
) -> Result<SecretString> {
    use vibeface_bridge::platform::secret;
    use zeroize::Zeroizing;
    let mut bytes = Zeroizing::new(Vec::new());
    if let Some(reference) = handed_over {
        let channel = secret::handed_over(reference)
            .with_context(|| format!("read the {label} the caller handed over"))?;
        channel.take(1026).read_to_end(&mut bytes)?;
        if bytes.last() == Some(&b'\n') {
            bytes.pop();
        }
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    } else {
        let mut console = secret::Console::open()
            .with_context(|| format!("{label} requires a terminal or --passphrase-fd"))?;
        let mut read = |prompt: &str, bytes: &mut Vec<u8>| -> Result<()> {
            console.prompt(prompt)?;
            loop {
                let byte = console
                    .read_byte()?
                    .context("the terminal closed before a passphrase was entered")?;
                if matches!(byte, b'\n' | b'\r') {
                    break;
                }
                ensure!(bytes.len() < 1024, "{label} exceeds its limit");
                bytes.push(byte);
            }
            console.prompt("\n")?;
            Ok(())
        };
        read(&format!("{prompt}: "), &mut bytes)?;
        if confirm {
            let mut again = Zeroizing::new(Vec::new());
            read(&format!("{prompt} again: "), &mut again)?;
            ensure!(*again == *bytes, "the two entries differ");
        }
    }
    ensure!(
        (12..=1024).contains(&bytes.len())
            && !bytes.iter().any(|byte| matches!(byte, b'\n' | b'\r' | 0)),
        "{label} must contain 12 to 1024 bytes on one line"
    );
    Ok(SecretString::new(
        String::from_utf8(bytes.to_vec()).with_context(|| format!("{label} must be UTF-8"))?,
    ))
}

#[allow(dead_code)]
fn private_dir(path: &Path) -> Result<()> {
    privatefs::create_dir(path)
}

#[cfg(test)]
#[allow(dead_code)]
fn private_write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        ensure!(
            privatefs::is_plain_file(&metadata),
            "private file path is not a regular file"
        );
    }
    privatefs::write_atomic(path, bytes)
}

fn relay_token(value: &str) -> Result<(String, PathBuf), String> {
    let (url, path) = value.split_once('=').ok_or("use URL=FILE")?;
    Ok((url.into(), path.into()))
}

async fn post_local(local: &LocalNode, path: &str, body: &Value, total: Duration) -> Result<Value> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(total)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let credential = vibeface_control::LocalHttpCredential::read(&local.data_dir)?;
    let url = Url::parse(local.node_url.as_deref().unwrap_or(&credential.origin))?;
    credential.require_origin(&url)?;
    let response = client
        .post(url.join(path.trim_start_matches('/'))?)
        .bearer_auth(credential.capability)
        .json(body)
        .send()
        .await
        .context("the local Node is unreachable")?;
    let status = response.status();
    let bytes = response.bytes().await?;
    ensure!(bytes.len() <= 4 * 1024 * 1024, "response too large");
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    ensure!(
        status.is_success(),
        "the Node refused it (HTTP {status}): {}",
        value["error"].as_str().unwrap_or_default()
    );
    Ok(value)
}

fn provider_bin(value: &str) -> Result<(vibeface_control::provider::Provider, PathBuf), String> {
    let (provider, path) = value.split_once('=').ok_or("use PROVIDER=PATH")?;
    Ok((manage::parse_provider(provider)?, path.into()))
}

fn absolute_path(value: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err("specify an absolute path".into())
    }
}

fn data_dir(value: &str) -> Result<PathBuf, String> {
    if value.is_empty() {
        Err(NO_HOME.into())
    } else {
        absolute_path(value)
    }
}

fn default_data_dir() -> PathBuf {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join(".vibeface"))
        .unwrap_or_default()
}

fn data_dir_or_home(dir: Option<PathBuf>) -> Result<PathBuf> {
    let dir = dir.unwrap_or_else(default_data_dir);
    ensure!(!dir.as_os_str().is_empty(), NO_HOME);
    ensure!(dir.is_absolute(), "specify an absolute data directory");
    Ok(dir)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as i64)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::Path;

    pub(crate) fn mark_runnable(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(windows)]
        let _ = path;
        assert!(vibeface_bridge::platform::privatefs::is_executable(path));
    }

    #[test]
    fn onboarding_cli_commands_parse_and_detect_json_mode() -> Result<()> {
        let init = Cli::try_parse_from([
            "vibeface",
            "init",
            "--data-dir",
            "/tmp/vf-node",
            "--no-web",
            "--no-mesh",
            "--json",
        ])?;
        assert!(init.is_json());
        let Some(Action::Init(init_opts)) = init.command else {
            bail!("expected init");
        };
        assert!(init_opts.json);
        let wire: InitOptions = (*init_opts).into();
        assert!(wire.no_web && wire.no_mesh);

        let join = Cli::try_parse_from([
            "vibeface",
            "join",
            "--data-dir",
            "/tmp/vf-node",
            "--name",
            "worker-node",
            "--json",
            "--no-wait",
            "-",
        ])?;
        assert!(join.is_json());
        let Some(Action::Join(join_opts)) = join.command else {
            bail!("expected join");
        };
        assert_eq!(join_opts.link, "-");
        assert_eq!(join_opts.name, "worker-node");
        assert!(join_opts.json && join_opts.no_wait);

        let create = Cli::try_parse_from([
            "vibeface",
            "client",
            "--client-dir",
            "/tmp/vf-client",
            "--passphrase-file",
            "/tmp/vf-pass",
            "--data-dir",
            "/tmp/vf-node",
            "--json",
            "create-network",
            "--recovery-file",
            "/tmp/vf-rec.json",
            "--recovery-password-file",
            "/tmp/vf-rec-pass",
            "--name",
            "agent-admin",
            "--node-name",
            "node-1",
        ])?;
        assert!(create.is_json());
        let Some(Action::Client(client_opts)) = create.command else {
            bail!("expected client");
        };
        assert_eq!(
            client_opts.access.passphrase_file.as_deref(),
            Some(Path::new("/tmp/vf-pass"))
        );
        let manage::ClientAction::CreateNetwork {
            recovery_password_file,
            recovery_password_fd,
            ..
        } = client_opts.command
        else {
            bail!("expected create-network");
        };
        assert_eq!(
            recovery_password_file.as_deref(),
            Some(Path::new("/tmp/vf-rec-pass"))
        );
        assert!(recovery_password_fd.is_none());

        let confirm =
            Cli::try_parse_from(["vibeface", "client", "--json", "confirm-join", "join-123"])?;
        assert!(confirm.is_json());
        let Some(Action::Client(confirm_opts)) = confirm.command else {
            bail!("expected client confirm-join");
        };
        assert!(matches!(
            confirm_opts.command,
            manage::ClientAction::ConfirmJoin { ref join_id } if join_id == "join-123"
        ));

        let approve_file = Cli::try_parse_from([
            "vibeface",
            "client",
            "--json",
            "approve",
            "join-123",
            "--code-file",
            "/tmp/vf-code",
            "--manage",
        ])?;
        assert!(approve_file.is_json());
        let Some(Action::Client(approve_opts)) = approve_file.command else {
            bail!("expected client approve");
        };
        let manage::ClientAction::Approve {
            join_id,
            manage,
            code,
            code_file,
            reject,
        } = approve_opts.command
        else {
            bail!("expected approve");
        };
        assert_eq!(join_id, "join-123");
        assert!(manage && !reject && code.is_none());
        assert_eq!(code_file.as_deref(), Some(Path::new("/tmp/vf-code")));

        let enroll_start = Cli::try_parse_from([
            "vibeface",
            "client",
            "--json",
            "enroll",
            "--name",
            "agent-2",
            "--no-wait",
            "-",
        ])?;
        assert!(enroll_start.is_json());
        let Some(Action::Client(enroll_opts)) = enroll_start.command else {
            bail!("expected enroll");
        };
        let manage::ClientAction::Enroll {
            link,
            no_wait,
            resume,
            code_output,
            ..
        } = enroll_opts.command
        else {
            bail!("expected enroll action");
        };
        assert_eq!(link.as_deref(), Some("-"));
        assert!(no_wait && !resume && code_output.is_none());

        let enroll_resume = Cli::try_parse_from([
            "vibeface",
            "client",
            "--json",
            "enroll",
            "--resume",
            "--no-wait",
            "--code-output",
            "/tmp/vf-code-out",
        ])?;
        let Some(Action::Client(resume_opts)) = enroll_resume.command else {
            bail!("expected enroll resume");
        };
        let manage::ClientAction::Enroll {
            link,
            no_wait,
            resume,
            code_output,
            ..
        } = resume_opts.command
        else {
            bail!("expected enroll resume action");
        };
        assert!(link.is_none() && no_wait && resume);
        assert_eq!(code_output.as_deref(), Some(Path::new("/tmp/vf-code-out")));

        let node_invite = Cli::try_parse_from([
            "vibeface",
            "node",
            "--data-dir",
            "/tmp/vf-node",
            "--json",
            "invite",
            "--secret-output",
            "/tmp/vf-invite.secret",
        ])?;
        assert!(node_invite.is_json());
        let Some(Action::Node(node_opts)) = node_invite.command else {
            bail!("expected node invite");
        };
        assert!(matches!(
            node_opts.command,
            manage::NodeAction::Invite {
                secret_output: Some(_)
            }
        ));

        let client_invite = Cli::try_parse_from([
            "vibeface",
            "client",
            "--json",
            "--secret-output",
            "/tmp/vf-client-invite.secret",
            "invite",
        ])?;
        assert!(client_invite.is_json());
        let Some(Action::Client(ci_opts)) = client_invite.command else {
            bail!("expected client invite");
        };
        assert_eq!(
            ci_opts.access.secret_output.as_deref(),
            Some(Path::new("/tmp/vf-client-invite.secret"))
        );

        let join_status = Cli::try_parse_from([
            "vibeface",
            "client",
            "--data-dir",
            "/tmp/vf-node",
            "--json",
            "node-join-status",
            "--code-output",
            "/tmp/vf-join-code",
        ])?;
        assert!(join_status.is_json());
        let Some(Action::Client(js_opts)) = join_status.command else {
            bail!("expected client node-join-status");
        };
        assert!(matches!(
            js_opts.command,
            manage::ClientAction::Lifecycle(client_lifecycle::LifecycleCommand::NodeJoinStatus {
                code_output: Some(_)
            })
        ));

        let discard = Cli::try_parse_from(["vibeface", "client", "--json", "discard-enrollment"])?;
        assert!(discard.is_json());
        let Some(Action::Client(discard_opts)) = discard.command else {
            bail!("expected client discard-enrollment");
        };
        assert!(matches!(
            discard_opts.command,
            manage::ClientAction::Lifecycle(client_lifecycle::LifecycleCommand::DiscardEnrollment)
        ));
        Ok(())
    }

    #[test]
    fn onboarding_cli_rejects_conflicting_flags_and_sanitizes_clap_errors() {
        // Conflicting --code and --code-file
        assert!(
            Cli::try_parse_from([
                "vibeface",
                "client",
                "approve",
                "j1",
                "--code",
                "123-456",
                "--code-file",
                "/tmp/code",
            ])
            .is_err()
        );
        // Conflicting --resume and link
        assert!(Cli::try_parse_from(["vibeface", "client", "enroll", "--resume", "-"]).is_err());
        // Conflicting --recovery-password-file and --recovery-password-fd
        assert!(
            Cli::try_parse_from([
                "vibeface",
                "client",
                "create-network",
                "--recovery-file",
                "/tmp/rec.json",
                "--recovery-password-file",
                "/tmp/rp",
                "--recovery-password-fd",
                "3",
            ])
            .is_err()
        );
        // Clap error JSON must not echo raw secret/url/path values
        let err = Cli::try_parse_from([
            "vibeface",
            "init",
            "--json",
            "--data-dir",
            "relative/secret-token-xyz",
        ])
        .err()
        .expect("relative data-dir must fail");
        let payload = onboarding::json_clap_error_payload(&err);
        let serialized = serde_json::to_string(&payload).unwrap();
        assert_eq!(payload["ok"], false);
        assert_eq!(payload["error"]["code"], "invalid_arguments");
        assert!(!serialized.contains("secret-token-xyz"));
    }
}
