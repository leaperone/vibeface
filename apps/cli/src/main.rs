use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Parser, Subcommand, ValueEnum};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::{IsTerminal, Read},
    net::{IpAddr, SocketAddr},
    num::{NonZeroU32, NonZeroUsize},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use vibeface_bridge::platform::privatefs;
use vibeface_bridge::transport;
use vibeface_control::{
    ControlRequest,
    init::{DEFAULT_LISTEN, DEFAULT_LOCAL_LISTEN, InitOptions},
    maintenance::{self, MaintenanceCommand, MaintenanceResponse, SecretString, WalletCommand},
    osc7501::{ProgramState, ProgramStatus, TerminalStatusReport},
};

mod cli_client;
mod client_commands;
mod client_lifecycle;
mod desktop_node;
mod logs;
mod manage;
mod mcp;
mod service;
mod terminal;
mod trace;
mod triage;
mod tui;
mod update;
mod watch;

const NO_HOME: &str = "no absolute home directory: pass --data-dir or set VIBEFACE_DATA_DIR";
#[derive(Parser)]
#[command(
    name = "vibeface",
    version,
    about = "Personal device network for local coding agents.",
    long_about = "Your coding agents, connected across your own devices.\n\nRun without a command to start this Node in the foreground.\nUse tui to observe it without starting or stopping anything.",
    after_help = "Examples:\n  Start this Node\n    vibeface\n\n  Watch your personal network\n    vibeface tui\n\n  Inspect from a script\n    vibeface status --json\n\n  Get the browser URL\n    vibeface access\n\nUse vibeface <command> --help for command options.",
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
    /// Show or change this Node's project roots, bot and write state.
    Node(manage::NodeOptions),
    /// Configure and check the AI providers on this Node.
    Provider(manage::ProviderOptions),
    /// List, create and manage bots, their schedules and memories.
    Bots(manage::BotsOptions),
    /// Inspect delivery orders and the Nodes that offer delivery.
    Delivery(manage::DeliveryOptions),
    /// Volunteer this Node's relay to the public mesh.
    Relay(manage::RelayOptions),
    /// Manage the personal network as an approved management client.
    Client(manage::ClientOptions),
    /// Talk to a Bot in its shared conversation.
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
    /// Call a local tool with JSON arguments.
    Tool {
        /// Tool name.
        name: String,
        /// Tool arguments as JSON.
        #[arg(long)]
        json: String,
        /// Stable reference for this tool call.
        #[arg(long)]
        call_ref: Option<String>,
    },
    /// Read from a Codex App Server or send a coordinated turn.
    Codex {
        /// Codex App Server socket path: the Node's own App Server. Give the user's own Codex
        /// App Server socket to read their sessions; `send` finds that one through the Node.
        #[arg(long, env = "VIBEFACE_CODEX_SOCKET")]
        socket: Option<PathBuf>,
        #[command(subcommand)]
        command: CodexCommand,
    },
    /// Run a command under a transparent PTY that observes OSC 7501 status updates.
    Watch(Watch),
    /// Report one OSC 7501 terminal status update to the local Node.
    Report(Report),
    /// Inspect or update the coordination queue.
    Triage(Triage),
    /// List pending coordination requests.
    Requests(LocalNode),
    /// Answer a coordination request.
    Respond {
        /// Request to answer.
        request_id: String,
        /// Response as JSON.
        result: String,
        /// Target Node ID.
        #[arg(long)]
        node: Option<String>,
        #[command(flatten)]
        local: LocalNode,
    },
    /// Append a structured log record.
    Log(logs::LogRecord),
    /// Read or follow structured Node logs.
    Logs(logs::Logs),
    /// Trace a turn and summarize bottlenecks.
    Trace(trace::Trace),
}

#[derive(Args)]
struct Init {
    /// Node data directory.
    #[arg(long, env = "VIBEFACE_DATA_DIR", value_parser = data_dir, default_value_os_t = default_data_dir())]
    data_dir: PathBuf,
    /// Address for peer connections.
    #[arg(long, default_value_t = DEFAULT_LISTEN)]
    listen: SocketAddr,
    /// Address for the local control API.
    #[arg(long, default_value_t = DEFAULT_LOCAL_LISTEN)]
    local_listen: SocketAddr,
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
    #[arg(long, value_enum, requires = "workspace")]
    manager: Option<triage::Provider>,
    /// Workspace for the coordinating Agent.
    #[arg(long, requires = "manager")]
    workspace: Option<PathBuf>,
    /// Model name for this provider.
    #[arg(long, requires = "manager")]
    model: Option<String>,
    /// Provider executable override.
    #[arg(long = "bin", value_name = "PROVIDER=PATH", value_parser = provider_bin)]
    bins: Vec<(triage::Provider, PathBuf)>,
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
}

impl From<Init> for InitOptions {
    fn from(args: Init) -> Self {
        Self {
            data_dir: args.data_dir,
            listen: args.listen,
            local_listen: args.local_listen,
            public_url: args.public_url,
            tls: args.tls,
            no_web: args.no_web,
            allowed_origins: args.allowed_origins,
            roots: args.roots,
            no_local_auto_access: args.no_local_auto_access,
            allow_insecure_lan: args.allow_insecure_lan,
            bins: args
                .bins
                .into_iter()
                .map(|(provider, path)| (provider.into(), path))
                .collect(),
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
            manager: args.manager.map(Into::into),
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
    /// Invite link from a device in your personal network.
    link: String,
    /// Node data directory.
    #[arg(long, env = "VIBEFACE_DATA_DIR", value_parser = data_dir, default_value_os_t = default_data_dir())]
    data_dir: PathBuf,
    /// Name for this device in your network.
    #[arg(long)]
    name: String,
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
        #[command(subcommand)]
        command: BootstrapAction,
    },
    /// Print this running Node's node link, for another Node's --bootstrap.
    Share,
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

#[derive(Subcommand)]
enum CodexCommand {
    /// Call a read-only App Server method.
    Call {
        /// App Server method name.
        method: String,
        /// Method parameters as JSON, in the App Server's own camelCase names, as in
        /// '{"threadId":"<thread>"}'.
        params: Option<String>,
    },
    /// Send a turn through the coordinator into an existing thread. The Node says which App
    /// Server has it: its own, or the user's own Codex set as the App Server socket, where the
    /// session keeps its own approval, sandbox and model. A thread neither has is refused with
    /// nothing registered or sent.
    Send {
        /// Thread ID.
        thread: String,
        /// Turn text.
        text: String,
        /// Stable turn ID.
        #[arg(long)]
        id: String,
        /// Model name for this provider.
        #[arg(long)]
        model: Option<String>,
        /// Provider reasoning effort.
        #[arg(long)]
        effort: Option<String>,
        /// Image attachment. Repeat for multiple images.
        #[arg(long)]
        image: Vec<String>,
    },
    /// Stream events for a thread.
    Watch {
        /// Thread ID.
        thread: String,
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

#[derive(Args)]
struct Watch {
    /// Application identifier fallback when OSC 7501 frames omit `app`.
    #[arg(long)]
    app: Option<String>,
    /// Stable terminal session identifier.
    #[arg(long)]
    session_id: Option<String>,
    /// Working directory for the child command and reported metadata.
    #[arg(long)]
    cwd: Option<PathBuf>,
    #[command(flatten)]
    local: LocalNode,
    /// Command and arguments to run under the transparent PTY.
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    command: Vec<String>,
}

#[derive(Args)]
struct Report {
    /// OSC 7501 state (`idle`, `working`, `blocked`, `done`, `error`, `clear`).
    #[arg(long, value_enum, conflicts_with_all = ["osc", "stdin", "test"])]
    state: Option<triage::ReportState>,
    /// OSC 7501 block kind (only valid with `--state blocked`).
    #[arg(long, value_enum, conflicts_with_all = ["osc", "stdin", "test"])]
    kind: Option<triage::ReportBlockKind>,
    /// OSC 7501 progress percentage (0..=100, only valid with `working` or `blocked`).
    #[arg(long, conflicts_with_all = ["osc", "stdin", "test"])]
    progress: Option<u8>,
    /// OSC 7501 hierarchical subtask ID (e.g. `build/tests`).
    #[arg(long, conflicts_with_all = ["osc", "stdin", "test"])]
    id: Option<String>,
    /// OSC 7501 application name (e.g. `claude`, `codex`, `pi`, `opencode`).
    #[arg(long, conflicts_with = "test")]
    app: Option<String>,
    /// Short notification title (UTF-8, max 192 bytes).
    #[arg(long, conflicts_with_all = ["osc", "stdin", "test"])]
    title: Option<String>,
    /// Detailed status message (UTF-8, max 2,048 bytes).
    #[arg(long, conflicts_with_all = ["osc", "stdin", "test"])]
    msg: Option<String>,
    /// Raw OSC 7501 payload (`key=value:...`) or full escape sequence.
    #[arg(long, conflicts_with_all = ["state", "stdin", "test"])]
    osc: Option<String>,
    /// Read either a JSON `TerminalStatusReport` or raw OSC 7501 payload from stdin.
    #[arg(long, conflicts_with_all = ["state", "osc", "test"])]
    stdin: bool,
    /// Stable terminal session identifier.
    #[arg(long)]
    session_id: Option<String>,
    /// Optional explicit turn identifier for cross-source deduplication.
    #[arg(long)]
    turn_id: Option<String>,
    /// Working directory associated with the terminal session.
    #[arg(long)]
    cwd: Option<PathBuf>,
    /// Optional PID of the reporting program.
    #[arg(long)]
    pid: Option<u32>,
    #[command(flatten)]
    local: LocalNode,
    /// Send a synthetic connectivity test report.
    #[arg(long, conflicts_with_all = ["state", "osc", "stdin"])]
    test: bool,
    /// Print the normalized JSON report without sending it.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
enum AttentionKind {
    Question,
    Approval,
    #[value(name = "browser-takeover")]
    BrowserTakeover,
}

#[derive(Args)]
struct Triage {
    #[command(subcommand)]
    action: TriageAction,
    #[command(flatten)]
    local: LocalNode,
}

fn parse_choice_json(raw: &str) -> Result<Value, String> {
    let value: Value =
        serde_json::from_str(raw).map_err(|error| format!("invalid --choice-json: {error}"))?;
    if !value.is_object() {
        return Err("--choice-json must be a JSON object with at least \"label\"".into());
    }
    Ok(value)
}

#[derive(Subcommand, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum TriageAction {
    /// List coordination events.
    Events {
        /// Return events after this Unix timestamp in milliseconds.
        #[arg(long)]
        since: Option<i64>,
    },
    /// Raise an event or request a decision.
    Raise {
        /// Stable coordination event ID.
        #[arg(long)]
        event_id: String,
        /// Event severity.
        #[arg(long, value_parser = ["info", "attention", "urgent"])]
        severity: String,
        /// Question shown to the user.
        #[arg(long)]
        question: String,
        /// Stable decision request ID.
        #[arg(long)]
        request_id: Option<String>,
        /// Kind of decision requested from the user.
        #[arg(long, value_enum)]
        attention_kind: Option<AttentionKind>,
        /// Answer choice. A plain question without --request-id takes two or three distinct choices; held approvals use the Node's own actions.
        #[arg(long = "choice")]
        choices: Vec<String>,
        /// Structured answer choice as JSON: {"label":"...","description":"...","recommended":true,"risk":"low|medium|high"}.
        #[arg(long = "choice-json", value_parser = parse_choice_json)]
        #[serde(skip_serializing_if = "Vec::is_empty")]
        choice_json: Vec<Value>,
        /// Explicitly mark one choice as recommended by exact label or 1-based index (forbidden on approvals).
        #[arg(long)]
        #[serde(skip_serializing_if = "Option::is_none")]
        recommended: Option<String>,
    },
    /// Dismiss a coordination event.
    Dismiss {
        /// Stable coordination event ID.
        #[arg(long)]
        event_id: String,
    },
    /// Show the triage, webhook and decision token settings.
    #[serde(skip)]
    Settings,
    /// Change triage settings with a JSON object; absent fields keep their value.
    #[serde(skip)]
    Configure { change: String },
    /// Send a test message to the configured webhook.
    #[serde(skip)]
    TestWebhook,
    /// Create a decision token; it is shown once.
    #[serde(skip)]
    CreateToken {
        #[arg(long, default_value = "")]
        label: String,
    },
    /// Revoke a decision token.
    #[serde(skip)]
    RevokeToken { token_id: String },
}

impl TriageAction {
    /// The settings actions run as the local operator; the rest go to the local triage API.
    fn operator(&self) -> Result<Option<(&'static str, Value)>> {
        Ok(Some(match self {
            Self::Settings => ("triage_settings", json!({})),
            Self::Configure { change } => (
                "configure_triage",
                serde_json::from_str(change).context("the change must be JSON")?,
            ),
            Self::TestWebhook => ("test_webhook", json!({})),
            Self::CreateToken { label } => ("create_decision_token", json!({"label":label})),
            Self::RevokeToken { token_id } => {
                ("revoke_decision_token", json!({"token_id":token_id}))
            }
            _ => return Ok(None),
        }))
    }
}

#[derive(Debug)]
struct CliExitCode(u8);

impl std::fmt::Display for CliExitCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "child exited with status {}", self.0)
    }
}

impl std::error::Error for CliExitCode {}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run_cli().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            if let Some(exit) = error.downcast_ref::<CliExitCode>() {
                return std::process::ExitCode::from(exit.0);
            }
            if let Some(failure) = error.downcast_ref::<CliToolFailure>() {
                eprintln!("{}", failure.0);
            } else {
                eprintln!("Error: {error:?}");
            }
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run_cli() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        None => {
            let data_dir = data_dir_or_home(cli.data_dir)?;
            let mut args = vec![
                "--data-dir".to_owned(),
                data_dir.to_string_lossy().into_owned(),
            ];
            if cli.no_web {
                args.push("--no-web".into());
            }
            if let Some(app_dir) = cli.app_dir {
                args.extend(["--app-dir".into(), app_dir.to_string_lossy().into_owned()]);
            }
            exec_core(&args.iter().map(String::as_str).collect::<Vec<_>>())
        }
        Some(Action::Serve(options)) => {
            let mut args = vec![
                "--data-dir".to_owned(),
                options.data_dir.to_string_lossy().into_owned(),
            ];
            if options.no_web {
                args.push("--no-web".into());
            }
            if let Some(app_dir) = options.app_dir {
                args.extend(["--app-dir".into(), app_dir.to_string_lossy().into_owned()]);
            }
            exec_core(&args.iter().map(String::as_str).collect::<Vec<_>>())
        }
        Some(Action::Init(options)) => {
            let result = control(ControlRequest::Init {
                options: Box::new((*options).into()),
            })
            .await?;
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
        Some(Action::Bots(options)) => manage::bots(options).await,
        Some(Action::Delivery(options)) => manage::delivery(options).await,
        Some(Action::Relay(options)) => manage::relay(options).await,
        Some(Action::Client(options)) => manage::client(options).await,
        Some(Action::Chat(options)) => cli_client::chat::run(options).await,
        Some(Action::Mcp(options)) => mcp::run(options).await,
        Some(Action::Tool {
            name,
            json,
            call_ref,
        }) => call_tool(name, json, call_ref).await,
        Some(Action::Codex { socket, command }) => codex(socket, command).await,
        Some(Action::Watch(options)) => watch_command(options).await,
        Some(Action::Report(options)) => report_command(options).await,
        Some(Action::Triage(options)) => match options.action.operator()? {
            Some((method, params)) => {
                let result = manage::operator(&options.local.data_dir, method, params).await?;
                println!("{}", serde_json::to_string_pretty(&result)?);
                Ok(())
            }
            None => triage_post(&options.local, serde_json::to_value(options.action)?).await,
        },
        Some(Action::Requests(local)) => triage_post(&local, json!({"action":"requests"})).await,
        Some(Action::Respond {
            request_id,
            result,
            node,
            local,
        }) => {
            let result: Value = serde_json::from_str(&result).context("result must be JSON")?;
            triage_post(
                &local,
                json!({"action":"respond","request_id":request_id,"result":result,"node":node}),
            )
            .await
        }
        Some(Action::Log(options)) => logs::log_record(options).await,
        Some(Action::Logs(options)) => logs::logs(options).await,
        Some(Action::Trace(options)) => trace::trace(options).await,
        Some(Action::Service(options)) => crate::service::run(options).await,
        Some(Action::Update(options)) => crate::update::run(options).await,
        Some(Action::DesktopNode(options)) => crate::desktop_node::run(options).await,
    }
}

#[cfg(any(target_os = "macos", test))]
fn resolved_macos_app_dir(
    original_binary: &Path,
    service_binary: &Path,
    args: &[&str],
) -> Option<PathBuf> {
    if service_binary == original_binary
        || args
            .iter()
            .any(|arg| *arg == "--app-dir" || *arg == "--no-web" || arg.starts_with("--app-dir="))
    {
        return None;
    }
    let web = original_binary.parent()?.join("web");
    let canonical = std::fs::canonicalize(web).ok()?;
    canonical.is_dir().then_some(canonical)
}

fn exec_core(args: &[&str]) -> Result<()> {
    let original = core_binary()?;
    #[cfg(target_os = "macos")]
    let binary = update::macos::service_core(&original)?;
    #[cfg(not(target_os = "macos"))]
    let binary = original;
    #[cfg(target_os = "macos")]
    let extra_app_dir = resolved_macos_app_dir(&original, &binary, args);
    #[cfg(unix)]
    {
        #[cfg(target_os = "macos")]
        let owned: Vec<String>;
        #[cfg(target_os = "macos")]
        let exec_args: Vec<&str> = if let Some(app_dir) = &extra_app_dir {
            owned = args
                .iter()
                .map(|s| (*s).to_owned())
                .chain([
                    "--app-dir".to_owned(),
                    app_dir.to_string_lossy().into_owned(),
                ])
                .collect();
            owned.iter().map(String::as_str).collect()
        } else {
            args.to_vec()
        };
        #[cfg(not(target_os = "macos"))]
        let exec_args = args;
        Err(vibeface_bridge::platform::program::become_program(
            &binary, &exec_args,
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
        MeshAction::Share => {
            let shared = manage::operator(&options.data_dir, "share_link", json!({})).await?;
            println!("{}", shared["link"].as_str().unwrap_or_default());
            return Ok(());
        }
        MeshAction::Status { .. } => json!({"op":"status"}),
        MeshAction::Records { role, limit, .. } => {
            json!({"op":"records","role":role,"limit":limit})
        }
        MeshAction::Bootstrap {
            command: BootstrapAction::Add { nodes },
        } => json!({"op":"bootstrap","add":nodes}),
        MeshAction::Bootstrap {
            command: BootstrapAction::Remove { nodes },
        } => json!({"op":"bootstrap","remove":nodes}),
    };
    let result = control(ControlRequest::Mesh {
        data_dir: options.data_dir.clone(),
        operation,
    })
    .await?;
    match options.command {
        MeshAction::Status { json: true } | MeshAction::Records { json: true, .. } => {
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
                None => println!("Neighbors: - (Node not running)"),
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
        MeshAction::Share => unreachable!("answered by the running Node above"),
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

async fn join(options: Join) -> Result<()> {
    let data_dir = options.data_dir.clone();
    let running = match inspect_node(&data_dir).await?.status {
        vibeface_control::inspection::NodeStatus::Running => true,
        vibeface_control::inspection::NodeStatus::Stopped => false,
        vibeface_control::inspection::NodeStatus::Unavailable => {
            bail!("Node inspection is unavailable; refusing offline join")
        }
    };
    if !running {
        let result = control(ControlRequest::Join {
            data_dir: data_dir.clone(),
            link: options.link.clone(),
            name: options.name.clone(),
        })
        .await?;
        match result["status"].as_str() {
            Some("joined") => {
                println!("已加入。运行 vibeface 后就能连接。");
                Ok(())
            }
            Some("waiting" | "confirming") => {
                join_through_running_node(&data_dir, &options.link, &options.name).await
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
        join_through_running_node(&data_dir, &options.link, &options.name).await
    }
}

async fn join_through_running_node(data_dir: &Path, link: &str, name: &str) -> Result<()> {
    let socket = inspect_socket(data_dir).await?;
    let mut shown = None;
    let mut unreachable = 0;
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
                bail!("Vibeface 正在更新。等它重新启动后，再运行同一条命令。");
            }
            Err(error) if error.downcast_ref::<maintenance::Refused>().is_some() => {
                bail!(join_failure_text(&error.to_string()));
            }
            Err(error) => {
                unreachable += 1;
                if unreachable < 5 {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
                bail!(
                    "连不上正在运行的 Vibeface（{error}）。\n加入可能还在进行：确认它在运行后，再运行同一条命令，会接着上次的请求，不会重复提交。"
                );
            }
        };
        unreachable = 0;
        let MaintenanceResponse::Join { join: status, .. } = response else {
            bail!("node returned an invalid join response");
        };
        let status = serde_json::to_value(status)?;
        let state = status["status"].as_str().unwrap_or_default();
        if shown.as_ref() != Some(&status) {
            match state {
                "waiting" => println!("已提交加入请求，等待管理设备批准。"),
                "confirming" => println!(
                    "安全码：{}。在「{}」上比对一致后允许。",
                    status["code"].as_str().unwrap_or_default(),
                    status["admin"].as_str().unwrap_or_default()
                ),
                "joined" => {
                    println!("已加入。这台电脑的 Vibeface 已开始同步，不用重启。");
                    return Ok(());
                }
                "failed" => bail!(join_failure_text(
                    status["reason"].as_str().unwrap_or_default()
                )),
                "cancelled" => bail!("这次加入已在这台电脑的网页上取消。"),
                _ => println!("{}", serde_json::to_string(&status)?),
            }
            shown = Some(status.clone());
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

async fn codex(socket: Option<PathBuf>, command: CodexCommand) -> Result<()> {
    use vibeface_control::agent::{Command as AgentCommand, run};
    let required_socket = || {
        socket
            .clone()
            .context("--socket or VIBEFACE_CODEX_SOCKET is required")
    };
    match command {
        CodexCommand::Call { method, params } => {
            run(&required_socket()?, AgentCommand::Call { method, params }).await
        }
        CodexCommand::Watch { thread } => {
            run(
                &required_socket()?,
                AgentCommand::Watch { thread_id: thread },
            )
            .await
        }
        CodexCommand::Send {
            thread,
            text,
            id,
            model,
            effort,
            image,
        } => {
            let args = json!({"thread":thread,"prompt":text,"call_ref":id,"agent":"codex","model":model,"effort":effort,"images":image});
            let tools = ToolContext::from_env().map_err(|error| {
                report_tool_failure("dispatch_work", &args, "authorization", false, &error)
            })?;
            let result = dispatch_work(&tools, &args, socket.as_deref())
                .await
                .map_err(|error| {
                    report_tool_failure(
                        "dispatch_work",
                        &args,
                        "execution",
                        error.is::<vibeface_control::agent::UnconfirmedDispatch>(),
                        &error,
                    )
                })?;
            println!("{}", serde_json::to_string(&result)?);
            Ok(())
        }
    }
}

async fn call_tool(name: String, raw: String, call_ref: Option<String>) -> Result<()> {
    let mut arguments: Value = serde_json::from_str(&raw)
        .context("invalid tool arguments JSON")
        .map_err(|error| {
            report_tool_failure(
                &name,
                &json!({"call_ref":call_ref}),
                "validation",
                false,
                &error,
            )
        })?;
    vibeface_control::tool_preflight::prepare_tool_arguments(
        &name,
        &mut arguments,
        call_ref.as_deref(),
    )
    .map_err(|error| {
        let reference = call_ref.as_deref().map(|id| json!(id)).or_else(|| {
            vibeface_control::tool_receipt::ToolOutcome::reference(&arguments).cloned()
        });
        report_tool_failure(
            &name,
            &json!({"call_ref":reference}),
            "validation",
            false,
            &error,
        )
    })?;
    let tools = ToolContext::from_env()
        .map_err(|error| report_tool_failure(&name, &arguments, "authorization", false, &error))?;
    if name != "dispatch_work" {
        let result = post_tool(&tools, &name, arguments.clone())
            .await
            .map_err(|error| report_tool_failure(&name, &arguments, "execution", true, &error))?;
        // Core performs schema validation and annotation at the authenticated HTTP boundary.
        println!("{}", serde_json::to_string(&result)?);
        return Ok(());
    }
    let result = {
        let socket = std::env::var_os("VIBEFACE_CODEX_SOCKET").map(PathBuf::from);
        dispatch_work(&tools, &arguments, socket.as_deref()).await
    };
    let result = result.map_err(|error| {
        report_tool_failure(
            &name,
            &arguments,
            "execution",
            error.is::<vibeface_control::agent::UnconfirmedDispatch>(),
            &error,
        )
    })?;
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}

async fn dispatch_work(
    tools: &ToolContext,
    arguments: &Value,
    socket: Option<&Path>,
) -> Result<Value> {
    let mut reply = vibeface_control::agent::dispatch(
        arguments,
        |ref_id| post_tool(tools, "call_lookup", json!({"call_ref":ref_id})),
        |args| post_tool(tools, "track_work", args),
        |work_id, report| post_tool(tools, "bind_work", json!({"work_id":work_id,"report":report})),
        |args| async move {
            let asked = json!({"agent":args["agent"],"thread":args["thread"],"continues":args["continues"]});
            let ready = post_tool(tools, "wait_work", asked).await?;
            serde_json::from_value(ready).context("the Node's wait_work answer is malformed")
        },
        socket,
    ).await?;
    let reference = arguments["call_ref"]
        .as_str()
        .context("dispatch requires call_ref")?;
    let record = reply
        .get_mut("call_record")
        .and_then(Value::as_object_mut)
        .context("dispatch response has no valid result record")
        .map_err(|error| {
            report_tool_failure("dispatch_work", arguments, "execution", true, &error)
        })?;
    dispatch_record(record, reference);
    Ok(reply)
}

fn dispatch_record(record: &mut serde_json::Map<String, Value>, reference: &str) {
    record.insert("tool".into(), json!("dispatch_work"));
    record.insert("call_ref".into(), json!(reference));
    if matches!(
        record.get("confirmation").and_then(Value::as_str),
        Some("unknown" | "pending")
    ) {
        record.insert("retry".into(), json!("lookup_same_ref"));
    }
}

fn origin(value: &str) -> Result<Url> {
    let url = Url::parse(value).context("invalid node URL")?;
    ensure!(
        matches!(url.scheme(), "http" | "https"),
        "node URL must use http or https"
    );
    ensure!(
        url.host_str().is_some() && url.username().is_empty() && url.password().is_none(),
        "node URL must not contain credentials"
    );
    ensure!(
        url.path() == "/" || url.path().is_empty(),
        "node URL must not contain a path"
    );
    ensure!(
        url.query().is_none() && url.fragment().is_none(),
        "node URL must not contain query or fragment"
    );
    Ok(url)
}

fn is_loopback(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

struct ToolContext {
    url: Url,
    token: String,
    token_file: Option<PathBuf>,
    client: reqwest::Client,
}

impl ToolContext {
    fn from_env() -> Result<Self> {
        let url = std::env::var("VIBEFACE_NODE_URL").ok();
        let token = std::env::var("VIBEFACE_TOOL_TOKEN").ok();
        let token_file = std::env::var_os("VIBEFACE_TOOL_TOKEN_FILE").map(PathBuf::from);
        if token.as_deref().is_some_and(|token| !token.is_empty()) {
            return Self::new(url.as_deref(), token.as_deref());
        }
        Self::new_with_token_file(url.as_deref(), token_file.as_deref())
    }

    fn new(node_url: Option<&str>, token: Option<&str>) -> Result<Self> {
        let context = || {
            let url = origin(node_url.context("VIBEFACE_NODE_URL is required")?)?;
            ensure!(
                is_loopback(&url),
                "SDK tools must connect to a loopback node URL"
            );
            let token = token.context("VIBEFACE_TOOL_TOKEN is required")?;
            ensure!(!token.is_empty(), "VIBEFACE_TOOL_TOKEN is empty");
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?;
            Ok(Self {
                url,
                token: token.to_owned(),
                token_file: None,
                client,
            })
        };
        context().context("tool authorization requires a live Bot turn; open an authenticated browser enrolled in your personal network and send a new task in the Bot chat for the Bot to dispatch; do not copy tool tokens from other sessions")
    }

    fn new_with_token_file(node_url: Option<&str>, token_file: Option<&Path>) -> Result<Self> {
        let url = origin(node_url.context("VIBEFACE_NODE_URL is required")?)?;
        ensure!(
            is_loopback(&url),
            "SDK tools must connect to a loopback node URL"
        );
        let token_file = token_file.context("VIBEFACE_TOOL_TOKEN is required")?;
        ensure!(
            !token_file.as_os_str().is_empty(),
            "VIBEFACE_TOOL_TOKEN_FILE is empty"
        );
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            url,
            token: String::new(),
            token_file: Some(token_file.to_owned()),
            client,
        })
    }

    fn authorization_token(&self) -> Result<String> {
        if let Some(path) = &self.token_file {
            let bytes = privatefs::read_private_bounded(path, 4096, "VIBEFACE_TOOL_TOKEN_FILE")?;
            let token =
                String::from_utf8(bytes).context("VIBEFACE_TOOL_TOKEN_FILE is not valid UTF-8")?;
            ensure!(!token.is_empty(), "VIBEFACE_TOOL_TOKEN_FILE is empty");
            return Ok(token);
        }
        ensure!(!self.token.is_empty(), "VIBEFACE_TOOL_TOKEN is empty");
        Ok(self.token.clone())
    }
}

#[derive(Debug)]
struct CliToolFailure(Value);
impl std::fmt::Display for CliToolFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0["error"].as_str().unwrap_or("tool call failed"))
    }
}
impl std::error::Error for CliToolFailure {}

async fn post_tool(tools: &ToolContext, name: &str, arguments: Value) -> Result<Value> {
    let token = tools.authorization_token()?;
    let request = tools
        .client
        .post(
            tools
                .url
                .join("sdk.v1.SdkCustomToolCallbackService/CallCustomTool")?,
        )
        .bearer_auth(token)
        .json(&json!({"toolName":name,"args":arguments,"agentId":"cli"}))
        .build()
        .map_err(|error| {
            report_tool_failure(name, &arguments, "execution", false, &error.into())
        })?;
    let response = tools.client.execute(request).await.map_err(|error| {
        let unknown = !error.is_connect();
        report_tool_failure(
            name,
            &arguments,
            "execution",
            unknown,
            &anyhow::Error::from(error).context("reach local node tool API"),
        )
    })?;
    let status = response.status();
    let after_send = |error| report_tool_failure(name, &arguments, "execution", true, &error);
    let body = bounded_body(response).await.map_err(after_send)?;
    if !status.is_success() {
        let failure = serde_json::from_slice::<Value>(&body).ok();
        if let Some(response) = failure
            .as_ref()
            .filter(|response| response.get("call_record").is_some())
        {
            vibeface_control::tool_receipt::validate_response(name, &arguments, response, false)
                .map_err(after_send)?;
            return Err(CliToolFailure(response.clone()).into());
        }
        let reason = failure
            .as_ref()
            .and_then(|value| value["error"].as_str())
            .unwrap_or_default();
        let error = anyhow::anyhow!("node tool rejected with HTTP {status}: {reason}");
        return Err(if status == reqwest::StatusCode::UNAUTHORIZED {
            report_tool_failure(name, &arguments, "authorization", false, &error)
        } else {
            after_send(error)
        });
    }
    let mut reply: Value = serde_json::from_slice(&body)
        .context("invalid node tool response")
        .map_err(after_send)?;
    let result = reply
        .get_mut("result")
        .context("node tool response has no result")
        .map_err(after_send)?;
    vibeface_control::tool_receipt::validate_response(name, &arguments, result, true)
        .map_err(after_send)?;
    Ok(result.take())
}

async fn bounded_body(response: reqwest::Response) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    transport::body(response, 1024 * 1024, &mut body)
        .await
        .map_err(|error| match error {
            transport::BodyError::TooLarge => anyhow::anyhow!("node response exceeds 1 MiB"),
            transport::BodyError::Read(error) => error.into(),
        })?;
    Ok(body)
}

fn tool_failure(
    name: &str,
    args: &Value,
    stage: &str,
    unknown: bool,
    error: &anyhow::Error,
) -> Value {
    let reference = args
        .get("call_ref")
        .or_else(|| args["arguments"].get("call_ref"));
    use vibeface_control::tool_receipt::{Approval, EffectReceipt, Execution};
    let evidence = EffectReceipt::from_error(error);
    if evidence.is_none()
        && let Some(failure) = error.downcast_ref::<CliToolFailure>()
    {
        let mut response = failure.0.clone();
        // Direct calls retain the authenticated server's complete record. A local
        // composite dispatch reports the sub-operation's evidence under its own reference.
        if name == "dispatch_work"
            && let Some(reference) = reference.and_then(Value::as_str)
            && let Some(record) = response["call_record"].as_object_mut()
        {
            dispatch_record(record, reference);
        }
        return response;
    }
    let execution = if unknown {
        Execution::Unknown
    } else {
        Execution::NotStarted
    };
    json!({"error":format!("{error:#}"),"code":match stage {
        "validation" => "invalid_tool_arguments",
        "authorization" => "tool_not_authorized",
        _ => "tool_execution_failed",
    }, "call_record":evidence.unwrap_or(execution.with(Approval::Unknown)).record(name,reference,stage)})
}

fn report_tool_failure(
    name: &str,
    args: &Value,
    stage: &str,
    unknown: bool,
    error: &anyhow::Error,
) -> anyhow::Error {
    CliToolFailure(tool_failure(name, args, stage, unknown, error)).into()
}

fn enrich_git_context(report: &mut TerminalStatusReport) {
    if report.cwd.is_empty() {
        return;
    }
    if report.repo.is_none() {
        report.repo = git(&report.cwd, &["rev-parse", "--show-toplevel"]).and_then(|top| {
            Path::new(&top)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        });
    }
    if report.git_branch.is_none() {
        report.git_branch = git(&report.cwd, &["rev-parse", "--abbrev-ref", "HEAD"]);
    }
    if report.git_head.is_none() {
        report.git_head = git(&report.cwd, &["rev-parse", "HEAD"]);
    }
}

fn build_report(options: &Report) -> Result<TerminalStatusReport> {
    let cwd = match &options.cwd {
        Some(path) => path.to_string_lossy().into_owned(),
        None => std::env::current_dir()?.to_string_lossy().into_owned(),
    };
    let session_id = options
        .session_id
        .clone()
        .unwrap_or_else(triage::default_session_id);
    if options.test {
        let mut report = TerminalStatusReport {
            session_id: "test".into(),
            turn_id: Some(uuid::Uuid::new_v4().to_string()),
            cwd,
            repo: None,
            git_branch: None,
            git_head: None,
            pid: options.pid.or_else(|| Some(std::process::id())),
            ts_ms: now_ms(),
            test: true,
            status: ProgramStatus {
                state: ProgramState::Idle,
                kind: None,
                progress: None,
                id: None,
                app: options.app.clone(),
                title: None,
                msg: None,
            },
        };
        enrich_git_context(&mut report);
        report.validate()?;
        return Ok(report);
    }
    let mut report = if options.stdin {
        let mut bytes = Vec::new();
        std::io::stdin().take(65_536).read_to_end(&mut bytes)?;
        let mut parsed = triage::parse_stdin_report(&bytes, || session_id.clone(), || cwd.clone())?;
        if let Some(id) = &options.session_id {
            parsed.session_id = id.clone();
        }
        if let Some(turn) = &options.turn_id {
            parsed.turn_id = Some(turn.clone());
        }
        if let Some(path) = &options.cwd {
            parsed.cwd = path.to_string_lossy().into_owned();
        }
        if let Some(pid) = options.pid {
            parsed.pid = Some(pid);
        }
        if parsed.status.app.is_none()
            && let Some(app) = &options.app
        {
            parsed.status.app = Some(app.clone());
        }
        if parsed.ts_ms <= 0 {
            parsed.ts_ms = now_ms();
        }
        parsed
    } else if let Some(osc) = &options.osc {
        let mut status = triage::parse_osc_input(osc)?;
        if status.app.is_none() {
            status.app = options.app.clone();
        }
        TerminalStatusReport {
            session_id,
            turn_id: options.turn_id.clone(),
            cwd,
            repo: None,
            git_branch: None,
            git_head: None,
            pid: options.pid,
            ts_ms: now_ms(),
            test: false,
            status,
        }
    } else {
        let state = options
            .state
            .context("pass --state, --osc, --stdin, or --test")?;
        TerminalStatusReport {
            session_id,
            turn_id: options.turn_id.clone(),
            cwd,
            repo: None,
            git_branch: None,
            git_head: None,
            pid: options.pid,
            ts_ms: now_ms(),
            test: false,
            status: ProgramStatus {
                state: state.into(),
                kind: options.kind.map(Into::into),
                progress: options.progress,
                id: options.id.clone(),
                app: options.app.clone(),
                title: options.title.clone(),
                msg: options.msg.clone(),
            },
        }
    };
    enrich_git_context(&mut report);
    report.validate()?;
    Ok(report)
}

async fn report_command(options: Report) -> Result<()> {
    let report = build_report(&options)?;
    let body = serde_json::to_value(&report)?;
    if options.dry_run {
        println!("{}", serde_json::to_string_pretty(&body)?);
        return Ok(());
    }
    let result = post_local(
        &options.local,
        triage::OBSERVATIONS_STATUS_PATH,
        &body,
        Duration::from_secs(5),
    )
    .await?;
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}

async fn watch_command(options: Watch) -> Result<()> {
    let (program, args) = options
        .command
        .split_first()
        .context("command is required")?;
    let cwd = match options.cwd {
        Some(path) => path,
        None => std::env::current_dir()?,
    };
    let cwd_text = cwd.to_string_lossy().into_owned();
    let session_id = options
        .session_id
        .unwrap_or_else(triage::default_session_id);
    ensure!(
        !session_id.trim().is_empty() && session_id.len() <= 256,
        "session_id must be 1..=256 bytes"
    );
    let default_app = options
        .app
        .or_else(|| triage::infer_app_from_command(program));
    if let Some(app) = default_app.as_deref() {
        vibeface_control::osc7501::validate_app(app)?;
    }
    let repo = git(&cwd_text, &["rev-parse", "--show-toplevel"]).and_then(|top| {
        Path::new(&top)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
    });
    let git_branch = git(&cwd_text, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let git_head = git(&cwd_text, &["rev-parse", "HEAD"]);
    let local = options.local;
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(2))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;

    let code = watch::run_pty_watch(
        program,
        args,
        &cwd,
        default_app,
        move |status, child_pid| {
            let local = LocalNode {
                data_dir: local.data_dir.clone(),
                node_url: local.node_url.clone(),
            };
            let client = client.clone();
            let report = TerminalStatusReport {
                session_id: session_id.clone(),
                turn_id: None,
                cwd: cwd_text.clone(),
                repo: repo.clone(),
                git_branch: git_branch.clone(),
                git_head: git_head.clone(),
                pid: Some(child_pid),
                ts_ms: now_ms(),
                test: false,
                status,
            };
            async move {
                if let Ok(body) = serde_json::to_value(&report) {
                    let _ = post_local_with_client(
                        &client,
                        &local,
                        triage::OBSERVATIONS_STATUS_PATH,
                        &body,
                    )
                    .await;
                }
            }
        },
    )
    .await?;
    if code != 0 {
        return Err(CliExitCode(code).into());
    }
    Ok(())
}

async fn triage_post(local: &LocalNode, mut body: Value) -> Result<()> {
    if let Ok(attempt) = std::env::var("VIBEFACE_TRIAGE_ATTEMPT") {
        body["_attempt"] = json!(attempt);
    }
    let result = post_local(local, "/api/triage", &body, Duration::from_secs(30)).await?;
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}

async fn post_local(local: &LocalNode, path: &str, body: &Value, total: Duration) -> Result<Value> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(total)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    post_local_with_client(&client, local, path, body).await
}

async fn post_local_with_client(
    client: &reqwest::Client,
    local: &LocalNode,
    path: &str,
    body: &Value,
) -> Result<Value> {
    let credential = vibeface_control::LocalHttpCredential::read(&local.data_dir)?;
    let url = origin(local.node_url.as_deref().unwrap_or(&credential.origin))?;
    credential.require_origin(&url)?;
    let response = client
        .post(url.join(path.trim_start_matches('/'))?)
        .bearer_auth(credential.capability)
        .json(body)
        .send()
        .await
        .context("the local Node is unreachable")?;
    let status = response.status();
    let value: Value =
        serde_json::from_slice(&bounded_body(response).await?).unwrap_or(Value::Null);
    ensure!(
        status.is_success(),
        "the Node refused it (HTTP {status}): {}",
        value["error"].as_str().unwrap_or_default()
    );
    Ok(value)
}

fn git(cwd: &str, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && !text.is_empty()).then_some(text)
}

#[cfg(test)]
fn private_dir(path: &Path) -> Result<()> {
    privatefs::create_dir(path)
}

#[cfg(test)]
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

fn provider_bin(value: &str) -> Result<(triage::Provider, PathBuf), String> {
    let (provider, path) = value.split_once('=').ok_or("use PROVIDER=PATH")?;
    Ok((
        triage::Provider::from_str(provider, false).map_err(|_| "unknown provider")?,
        path.into(),
    ))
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
mod tests {
    use super::*;

    fn parsed_init(arguments: &[&str]) -> InitOptions {
        let cli = Cli::try_parse_from(arguments).unwrap();
        let Some(Action::Init(args)) = cli.command else {
            panic!("expected init")
        };
        (*args).into()
    }

    #[test]
    fn init_cli_defaults_match_the_shared_request_and_help() {
        use clap::CommandFactory;
        let options = parsed_init(&["vibeface", "init", "--data-dir", TEST_DATA_NODE]);
        assert_eq!(options, InitOptions::new(PathBuf::from(TEST_DATA_NODE)));
        let mut command = Cli::command();
        let help = command
            .find_subcommand_mut("init")
            .unwrap()
            .render_long_help()
            .to_string();
        assert!(help.contains("[default: 127.0.0.1:4790]"));
        assert!(help.contains("[default: 127.0.0.1:4791]"));
    }

    #[test]
    fn every_init_cli_option_reaches_the_typed_request() {
        let bin = format!("claude={TEST_BIN_PATH}");
        let token = format!("https://relay.example={TEST_ONE_DIR}");
        let options = parsed_init(&[
            "vibeface",
            "init",
            "--data-dir",
            TEST_DATA_NODE,
            "--listen",
            "127.0.0.1:4800",
            "--local-listen",
            "127.0.0.1:4801",
            "--public-url",
            "https://app.example",
            "--tls",
            "--no-web",
            "--allowed-origin",
            "https://one.example",
            "--allowed-origin",
            "https://two.example",
            "--root",
            TEST_ONE_DIR,
            "--root",
            TEST_TWO_DIR,
            "--no-local-auto-access",
            "--allow-insecure-lan",
            "--manager",
            "cursor",
            "--workspace",
            TEST_APP_DIR,
            "--model",
            "custom-model",
            "--bin",
            &bin,
            "--codex-socket",
            TEST_PRIVATE_NODE,
            "--relay",
            "https://relay.example",
            "--relay-token",
            &token,
            "--relay-listen",
            "127.0.0.1:4802",
            "--relay-url",
            "https://relay.local",
            "--relay-operator-token",
            TEST_TWO_DIR,
            "--relay-open",
            "--relay-rate",
            "65536",
            "--relay-max-clients",
            "512",
            "--relay-max-clients-per-ip",
            "16",
            "--forward-any",
            "--forward-sessions",
            "32",
            "--forward-queue",
            "192",
            "--forward-rate",
            "262144",
            "--forward-per-ip",
            "8",
            "--trusted-proxy",
            "203.0.113.1",
            "--no-mesh",
            "--mesh-network",
            "lab",
            "--bootstrap",
            "controlled-node-link",
        ]);
        assert_eq!(
            serde_json::to_value(ControlRequest::Init {
                options: Box::new(options),
            })
            .unwrap(),
            json!({
                "command": "init", "options": {
                    "data_dir": TEST_DATA_NODE,
                    "listen": "127.0.0.1:4800", "local_listen": "127.0.0.1:4801",
                    "public_url": "https://app.example", "tls": true, "no_web": true,
                    "allowed_origins": ["https://one.example", "https://two.example"],
                    "roots": [TEST_ONE_DIR, TEST_TWO_DIR], "no_local_auto_access": true,
                    "allow_insecure_lan": true,
                    "manager": "cursor", "workspace": TEST_APP_DIR, "model": "custom-model",
                    "bins": [["claude", TEST_BIN_PATH]], "codex_socket": TEST_PRIVATE_NODE,
                    "relays": ["https://relay.example"], "relay_tokens": [["https://relay.example", TEST_ONE_DIR]],
                    "relay_listen": "127.0.0.1:4802", "relay_url": "https://relay.local",
                    "relay_operator_token": TEST_TWO_DIR, "relay_open": true, "relay_rate": 65536,
                    "relay_max_clients": 512, "relay_max_clients_per_ip": 16,
                    "forward_any": true, "forward_sessions": 32, "forward_queue": 192,
                    "forward_rate": 262144, "forward_per_ip": 8, "trusted_proxies": ["203.0.113.1"],
                    "no_mesh": true, "mesh_network": "lab", "bootstrap": ["controlled-node-link"]
                }
            })
        );
    }

    #[test]
    fn init_cli_maps_every_provider_and_rejects_partial_manager_or_zero_limits() {
        for provider in ["codex", "cursor", "claude", "pi", "opencode", "antigravity"] {
            let bin = format!("{provider}={TEST_BIN_PATH}");
            let options = parsed_init(&[
                "vibeface",
                "init",
                "--data-dir",
                TEST_DATA_NODE,
                "--manager",
                provider,
                "--workspace",
                TEST_APP_DIR,
                "--bin",
                &bin,
            ]);
            let wire = serde_json::to_value(options).unwrap();
            assert_eq!(wire["manager"], json!(provider));
            assert_eq!(wire["workspace"], json!(TEST_APP_DIR));
            assert_eq!(wire["model"], json!(null));
            assert_eq!(wire["bins"], json!([[provider, TEST_BIN_PATH]]));
        }
        for tail in [
            vec!["--manager", "codex"],
            vec!["--workspace", TEST_APP_DIR],
            vec!["--model", "custom-model"],
            vec!["--manager", "unknown", "--workspace", TEST_APP_DIR],
            vec!["--relay-listen", "127.0.0.1:4802", "--relay-rate", "0"],
            vec!["--forward-per-ip", "0"],
        ] {
            let mut args = vec!["vibeface", "init", "--data-dir", TEST_DATA_NODE];
            args.extend(tail);
            assert!(Cli::try_parse_from(args).is_err());
        }
    }

    #[test]
    fn plain_sync_description_clamps_future_timestamp() {
        assert_eq!(plain_sync_description(Some(3001), 1000), "synced 0s ago");
    }

    #[test]
    fn plain_sync_description_preserves_missing_and_seconds_format() {
        assert_eq!(plain_sync_description(None, 1000), "never synced");
        for (now_ms, expected) in [
            (1000, "synced 0s ago"),
            (1999, "synced 0s ago"),
            (2000, "synced 1s ago"),
            (2999, "synced 1s ago"),
            (62000, "synced 61s ago"),
        ] {
            assert_eq!(plain_sync_description(Some(1000), now_ms), expected);
        }
    }

    #[test]
    fn plain_sync_description_saturates_timestamp_extremes() {
        assert_eq!(
            plain_sync_description(Some(i64::MIN), i64::MAX),
            "synced 9223372036854775s ago"
        );
        assert_eq!(
            plain_sync_description(Some(i64::MAX), i64::MIN),
            "synced 0s ago"
        );
        assert_eq!(
            plain_sync_description(Some(i64::MAX), i64::MAX),
            "synced 0s ago"
        );
        assert_eq!(
            plain_sync_description(Some(i64::MIN), i64::MIN),
            "synced 0s ago"
        );
    }

    pub(crate) fn mark_runnable(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // Windows carries the right to run in the name, which the fixtures already use.
        #[cfg(windows)]
        let _ = path;
        assert!(vibeface_bridge::platform::privatefs::is_executable(path));
    }

    const TEST_PRIVATE_NODE: &str = if cfg!(windows) {
        r"C:\vibeface\private\node"
    } else {
        "/private/node"
    };
    const TEST_DATA_NODE: &str = if cfg!(windows) {
        r"C:\vibeface\data\node"
    } else {
        "/data/node"
    };
    const TEST_PRIVATE_NODE_WITH_SPACE: &str = if cfg!(windows) {
        r"C:\vibeface\private\node data"
    } else {
        "/private/node data"
    };
    const TEST_APP_DIR: &str = if cfg!(windows) {
        r"C:\vibeface\app"
    } else {
        "/app"
    };
    const TEST_ONE_DIR: &str = if cfg!(windows) {
        r"C:\vibeface\one"
    } else {
        "/one"
    };
    const TEST_TWO_DIR: &str = if cfg!(windows) {
        r"C:\vibeface\two"
    } else {
        "/two"
    };
    const TEST_BIN_PATH: &str = if cfg!(windows) {
        r"C:\vibeface\bin\claude"
    } else {
        "/opt/bin/claude"
    };

    #[test]
    fn tui_is_explicit_read_only_and_help_describes_every_command() {
        use clap::CommandFactory;
        let options =
            Cli::try_parse_from(["vibeface", "tui", "--data-dir", TEST_PRIVATE_NODE]).unwrap();
        let Some(Action::Tui(options)) = options.command else {
            panic!("expected tui")
        };
        assert_eq!(options.data_dir, Path::new(TEST_PRIVATE_NODE));
        assert!(Cli::try_parse_from(["vibeface", "tui", "--json"]).is_err());
        assert!(Cli::try_parse_from(["vibeface", "tui", "--data-dir", "relative"]).is_err());
        let command = Cli::command();
        for subcommand in command.get_subcommands() {
            assert!(
                subcommand.get_about().is_some(),
                "{}",
                subcommand.get_name()
            );
        }
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("Run without a command to start this Node"));
        assert!(help.contains("vibeface status --json"));
    }

    #[test]
    fn triage_attention_kind_parses_and_serializes_for_the_existing_request_boundary() {
        let base = [
            "vibeface",
            "triage",
            "raise",
            "--event-id",
            "event",
            "--severity",
            "attention",
            "--question",
            "Continue in this browser",
            "--request-id",
            "request",
            "--choice",
            "Continue",
        ];
        for (flag, expected) in [
            (None, Value::Null),
            (Some("question"), json!("question")),
            (Some("approval"), json!("approval")),
            (Some("browser-takeover"), json!("browser_takeover")),
        ] {
            let mut args = base.to_vec();
            if let Some(flag) = flag {
                args.extend(["--attention-kind", flag]);
            }
            let Some(Action::Triage(options)) = Cli::try_parse_from(args).unwrap().command else {
                panic!("expected triage")
            };
            let body = serde_json::to_value(options.action).unwrap();
            assert_eq!(
                body,
                json!({"action":"raise","event_id":"event","severity":"attention","question":"Continue in this browser","request_id":"request","attention_kind":expected,"choices":["Continue"]})
            );
        }
    }

    #[test]
    fn triage_structured_choices_and_recommended_serialize_cleanly() {
        let args = [
            "vibeface",
            "triage",
            "raise",
            "--event-id",
            "event",
            "--severity",
            "attention",
            "--question",
            "Pick rollout path",
            "--choice-json",
            r#"{"label":"Canary first","description":"Roll out to 10% traffic","recommended":true,"risk":"low"}"#,
            "--choice-json",
            r#"{"label":"Full rollout","description":"Immediate 100% cutover","risk":"high"}"#,
            "--recommended",
            "1",
        ];
        let Some(Action::Triage(options)) = Cli::try_parse_from(args).unwrap().command else {
            panic!("expected triage")
        };
        let body = serde_json::to_value(options.action).unwrap();
        assert_eq!(body["recommended"], json!("1"));
        assert_eq!(body["choice_json"].as_array().unwrap().len(), 2);
        assert_eq!(body["choice_json"][0]["recommended"], json!(true));
        assert_eq!(body["choice_json"][1]["risk"], json!("high"));
    }

    #[test]
    fn receiving_key_commands_require_an_explicit_stable_intent() {
        let intent = uuid::Uuid::new_v4().to_string();
        let data_dir = std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        for action in ["register-key", "rotate-key", "revoke-key"] {
            assert!(
                Cli::try_parse_from([
                    "vibeface",
                    "wallet",
                    "--data-dir",
                    &data_dir,
                    action,
                    "--gas-cap",
                    "1000000"
                ])
                .is_err()
            );
            assert!(
                Cli::try_parse_from([
                    "vibeface",
                    "wallet",
                    "--data-dir",
                    &data_dir,
                    action,
                    "--intent-id",
                    &intent,
                    "--gas-cap",
                    "1000000"
                ])
                .is_ok()
            );
        }
    }

    #[test]
    fn wallet_passphrase_requires_a_protected_channel_and_cli_never_accepts_it_as_text()
    -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("vibeface-wallet-cli-{}", uuid::Uuid::new_v4()));
        private_dir(&dir)?;
        let path = dir.join("synthetic-passphrase");
        private_write(&path, b"synthetic test passphrase\n")?;
        read_wallet_passphrase(Some(handed_over_reference(&fs::File::open(&path)?)))?;
        let readable_by_anyone = widely_readable_file(&path)?;
        assert!(
            read_wallet_passphrase(Some(handed_over_reference(&fs::File::open(
                readable_by_anyone
            )?)))
            .is_err()
        );
        let data_dir = dir.to_string_lossy();
        assert!(
            Cli::try_parse_from([
                "vibeface",
                "wallet",
                "--data-dir",
                &data_dir,
                "unlock",
                "--passphrase",
                "text"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "vibeface",
                "wallet",
                "--data-dir",
                &data_dir,
                "unlock",
                "--passphrase-fd",
                "3"
            ])
            .is_ok()
        );
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn codex_call_refuses_turn_writes_before_reaching_the_app_server() {
        use vibeface_control::agent::{Command as AgentCommand, run};
        let socket = Path::new("/nonexistent/vibeface-codex.sock");
        for method in [
            "turn/start",
            "turn/steer",
            "turn/interrupt",
            "thread/start",
            "review/start",
        ] {
            let refused = run(
                socket,
                AgentCommand::Call {
                    method: method.into(),
                    params: None,
                },
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(
                refused.contains(method) && refused.contains("codex send"),
                "{refused}"
            );
        }
    }

    #[test]
    fn data_directory_defaults_to_home_unless_named() {
        let named = std::env::temp_dir().join("named-node");
        assert_eq!(data_dir_or_home(Some(named.clone())).unwrap(), named);
        assert!(data_dir_or_home(Some(PathBuf::from("relative"))).is_err());
        assert!(data_dir_or_home(Some(PathBuf::new())).is_err());
    }

    #[test]
    fn cli_direct_start_keeps_data_directory_arguments_unambiguous() {
        let default = Cli::try_parse_from(["vibeface"]).unwrap();
        assert!(default.command.is_none() && default.data_dir.is_none());
        let direct = Cli::try_parse_from(["vibeface", "--data-dir", TEST_PRIVATE_NODE]).unwrap();
        assert!(direct.command.is_none());
        assert_eq!(direct.data_dir.unwrap(), Path::new(TEST_PRIVATE_NODE));
        let explicit =
            Cli::try_parse_from(["vibeface", "serve", "--data-dir", TEST_PRIVATE_NODE]).unwrap();
        let Some(Action::Serve(options)) = explicit.command else {
            panic!("expected serve")
        };
        assert_eq!(options.data_dir, Path::new(TEST_PRIVATE_NODE));
        assert!(
            Cli::try_parse_from(["vibeface", "--data-dir", TEST_DATA_NODE, "--no-web"])
                .unwrap()
                .no_web
        );
        let explicit = Cli::try_parse_from([
            "vibeface",
            "serve",
            "--data-dir",
            TEST_DATA_NODE,
            "--no-web",
            "--app-dir",
            TEST_APP_DIR,
        ])
        .unwrap();
        let Some(Action::Serve(options)) = explicit.command else {
            panic!("expected serve")
        };
        assert!(options.no_web && options.app_dir.as_deref() == Some(Path::new(TEST_APP_DIR)));
        assert!(
            Cli::try_parse_from([
                "vibeface",
                "--data-dir",
                TEST_ONE_DIR,
                "serve",
                "--data-dir",
                TEST_TWO_DIR
            ])
            .is_err()
        );
        assert!(Cli::try_parse_from(["vibeface", "--data-dir", "relative"]).is_err());
    }

    #[test]
    fn mesh_share_and_bootstrap_take_node_links() {
        let cli = Cli::try_parse_from(["vibeface", "mesh", "--data-dir", TEST_DATA_NODE, "share"])
            .unwrap();
        assert!(matches!(
            cli.command,
            Some(Action::Mesh(MeshOptions {
                command: MeshAction::Share,
                ..
            }))
        ));
        assert!(Cli::try_parse_from(["vibeface", "mesh", "share", "extra"]).is_err());
        let link = "vibeface://node/82169062e48d543dc9af8e02340c5248d6fcbe43fceb7d593ab069e7e483c235?addr=203.0.113.5:4790";
        let cli = Cli::try_parse_from(["vibeface", "mesh", "bootstrap", "add", link]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Action::Mesh(MeshOptions {
                command: MeshAction::Bootstrap {
                    command: BootstrapAction::Add { nodes }
                },
                ..
            })) if nodes == [link]
        ));
    }

    #[test]
    fn cli_requires_one_invite_link_and_supports_accountless_flags() {
        assert!(Cli::try_parse_from(["vibeface", "join"]).is_err());
        assert!(Cli::try_parse_from(["vibeface", "pair", "--invite", "abc"]).is_err());
        assert!(
            Cli::try_parse_from([
                "vibeface",
                "join",
                "vibeface://join/vibeface1abc",
                "--name",
                "Build Node",
                "--data-dir",
                TEST_DATA_NODE
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "vibeface",
                "join",
                "vibeface://join/vibeface1abc",
                "--data-dir",
                TEST_DATA_NODE
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from(["vibeface", "access", "--json", "--data-dir", TEST_DATA_NODE])
                .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "vibeface",
                "access",
                "--enable",
                "--data-dir",
                TEST_DATA_NODE
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["vibeface", "access", "--enable", "--disable"]).is_err());
        assert!(Cli::try_parse_from(["vibeface", "status", "--enable"]).is_err());
        for action in [
            "install",
            "start",
            "stop",
            "restart",
            "status",
            "uninstall",
            "install-updater",
            "uninstall-updater",
        ] {
            assert!(
                Cli::try_parse_from([
                    "vibeface",
                    "service",
                    action,
                    "--data-dir",
                    TEST_PRIVATE_NODE_WITH_SPACE
                ])
                .is_ok()
            );
        }
        assert!(
            Cli::try_parse_from([
                "vibeface",
                "init",
                "--data-dir",
                TEST_DATA_NODE,
                "--relay",
                "https://relay.test",
                "--relay-listen",
                "0.0.0.0:3340",
                "--relay-url",
                "https://relay.test"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "vibeface",
                "init",
                "--data-dir",
                TEST_DATA_NODE,
                "--manager",
                "cursor",
                "--workspace",
                ".",
                "--bin",
                "cursor=/opt/bin/agent"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "vibeface",
                "init",
                "--data-dir",
                TEST_DATA_NODE,
                "--manager",
                "cursor_sdk",
                "--workspace",
                "."
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "vibeface",
                "init",
                "--data-dir",
                TEST_DATA_NODE,
                "--bin",
                TEST_BIN_PATH
            ])
            .is_err()
        );
        assert!(Cli::try_parse_from(["vibeface", "tool", "dispatch_work", "--json", "{}"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "vibeface",
                "codex",
                "--socket",
                "/tmp/codex.sock",
                "send",
                "t",
                "hi",
                "--id",
                "m",
                "--image",
                "a.png",
                "--image",
                "b.png"
            ])
            .is_ok()
        );
    }

    #[test]
    fn node_url_rejects_paths_and_embedded_credentials() {
        for value in [
            "http://user:password@localhost:4790",
            "http://localhost/api",
            "http://localhost/?token=secret",
            "file:///tmp/socket",
        ] {
            assert!(origin(value).is_err());
        }
        assert!(is_loopback(&origin("http://127.0.0.1:4790").unwrap()));
        assert!(is_loopback(&origin("http://[::1]:4790").unwrap()));
        assert!(!is_loopback(&origin("http://192.168.1.5:4790").unwrap()));
    }

    #[test]
    fn tool_preflight_authorization_is_not_started_but_send_failures_remain_unknown() {
        let args = json!({"call_ref":"dispatch-preflight"});
        let error = anyhow::anyhow!("VIBEFACE_TOOL_TOKEN is required");
        let rejected = tool_failure("dispatch_work", &args, "authorization", false, &error);
        assert_eq!(rejected["code"], "tool_not_authorized");
        assert_eq!(rejected["call_record"]["stage"], "authorization");
        assert_eq!(rejected["call_record"]["execution"], "not_started");
        assert_eq!(rejected["call_record"]["confirmation"], "confirmed");
        assert_eq!(rejected["call_record"]["retry"], "none");

        let unknown = tool_failure("dispatch_work", &args, "execution", true, &error);
        assert_eq!(unknown["code"], "tool_execution_failed");
        assert_eq!(unknown["call_record"]["execution"], "unknown");
        assert_eq!(unknown["call_record"]["confirmation"], "unknown");
        assert_eq!(unknown["call_record"]["retry"], "lookup_same_ref");
    }

    #[test]
    fn tool_preflight_rejects_missing_or_invalid_context_without_exposing_credentials() {
        let token = "fixture-tool-token-do-not-log";
        for (url, token, reason) in [
            (None, Some(token), "VIBEFACE_NODE_URL is required"),
            (
                Some("http://127.0.0.1:1"),
                None,
                "VIBEFACE_TOOL_TOKEN is required",
            ),
            (
                Some("http://127.0.0.1:1"),
                Some(""),
                "VIBEFACE_TOOL_TOKEN is empty",
            ),
            (
                Some("fixture-tool-token-do-not-log"),
                Some(token),
                "invalid node URL",
            ),
            (
                Some("https://example.invalid"),
                Some(token),
                "SDK tools must connect to a loopback node URL",
            ),
            (
                Some("http://user:fixture-tool-token-do-not-log@localhost"),
                Some(token),
                "node URL must not contain credentials",
            ),
            (
                Some("http://localhost/?token=fixture-tool-token-do-not-log"),
                Some(token),
                "node URL must not contain query or fragment",
            ),
        ] {
            let Err(error) = ToolContext::new(url, token) else {
                panic!("invalid tool context was accepted")
            };
            let response = tool_failure(
                "dispatch_work",
                &json!({"call_ref":"dispatch-preflight"}),
                "authorization",
                false,
                &error,
            );
            let message = response["error"].as_str().unwrap();
            assert!(message.contains(reason));
            assert!(message.contains("new task in the Bot chat"));
            assert!(message.contains("do not copy tool tokens"));
            assert!(!message.contains("fixture-tool-token-do-not-log"));
            assert_eq!(response["call_record"]["execution"], "not_started");
            assert_eq!(response["call_record"]["retry"], "none");
        }
    }

    #[test]
    fn tool_preflight_accepts_loopback_context_without_sending() {
        for url in [
            "http://127.0.0.1:1",
            "http://[::1]:1",
            "http://localhost:1",
            "https://localhost:1",
        ] {
            let context = ToolContext::new(Some(url), Some("fixture-token")).unwrap();
            assert_eq!(context.url.as_str().trim_end_matches('/'), url);
            assert_eq!(context.token, "fixture-token");
        }
    }

    #[test]
    fn resident_tool_context_reads_the_current_token_file_for_each_call() {
        let dir =
            std::env::temp_dir().join(format!("vibeface-tool-token-{}", uuid::Uuid::new_v4()));
        privatefs::create_dir(&dir).unwrap();
        let path = dir.join("token");
        privatefs::write_atomic(&path, b"first-token").unwrap();
        let context =
            ToolContext::new_with_token_file(Some("http://127.0.0.1:1"), Some(&path)).unwrap();
        assert_eq!(context.authorization_token().unwrap(), "first-token");
        privatefs::write_atomic(&path, b"second-token").unwrap();
        assert_eq!(context.authorization_token().unwrap(), "second-token");
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn resident_tool_context_rejects_token_file_links_and_oversized_files() {
        let dir =
            std::env::temp_dir().join(format!("vibeface-tool-token-{}", uuid::Uuid::new_v4()));
        privatefs::create_dir(&dir).unwrap();
        let target = dir.join("target");
        let link = dir.join("link");
        privatefs::write_atomic(&target, b"token").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let linked =
            ToolContext::new_with_token_file(Some("http://127.0.0.1:1"), Some(&link)).unwrap();
        assert!(linked.authorization_token().is_err());
        privatefs::write_atomic(&target, &vec![b'x'; 4097]).unwrap();
        let oversized =
            ToolContext::new_with_token_file(Some("http://127.0.0.1:1"), Some(&target)).unwrap();
        assert!(oversized.authorization_token().is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn report_builds_valid_osc_7501_payloads_from_flags_and_raw_osc() -> Result<()> {
        let cli = Cli::try_parse_from([
            "vibeface",
            "report",
            "--state",
            "blocked",
            "--kind",
            "permission",
            "--app",
            "claude",
            "--session-id",
            "term-42",
            "--title",
            "Need approval",
            "--msg",
            "Run cargo test?",
            "--cwd",
            "/tmp",
            "--dry-run",
        ])?;
        let Some(Action::Report(options)) = cli.command else {
            bail!("expected Report action");
        };
        let built = build_report(&options)?;
        assert_eq!(built.session_id, "term-42");
        assert_eq!(built.status.state, ProgramState::Blocked);
        assert_eq!(
            built.status.kind,
            Some(vibeface_control::osc7501::BlockKind::Permission)
        );
        assert_eq!(built.status.app.as_deref(), Some("claude"));
        assert_eq!(built.status.msg.as_deref(), Some("Run cargo test?"));

        let osc_cli = Cli::try_parse_from([
            "vibeface",
            "report",
            "--osc",
            "state=done:app=codex:msg=ZG9uZQ==",
            "--session-id",
            "term-43",
            "--cwd",
            "/tmp",
        ])?;
        let Some(Action::Report(osc_options)) = osc_cli.command else {
            bail!("expected Report action");
        };
        let osc_built = build_report(&osc_options)?;
        assert_eq!(osc_built.status.state, ProgramState::Done);
        assert_eq!(osc_built.status.app.as_deref(), Some("codex"));
        assert_eq!(osc_built.status.msg.as_deref(), Some("done"));

        assert!(Cli::try_parse_from(["vibeface", "hooks", "install"]).is_err());
        assert!(Cli::try_parse_from(["vibeface", "hook", "claude"]).is_err());
        Ok(())
    }

    #[test]
    fn private_writes_replace_whole_files_and_preserve_failed_replacements() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vibeface-write-{}", uuid::Uuid::new_v4()));
        private_dir(&dir)?;
        let path = dir.join("status.json");
        private_write(&path, b"old complete content")?;
        private_write(&path, b"new complete content")?;
        assert_eq!(fs::read(&path)?, b"new complete content");
        privatefs::ensure_private(&path, "the status fixture")?;
        let linked = dir.join("linked");
        privatefs::link_dir(&fs::canonicalize(&dir)?, &linked)?;
        assert!(private_write(&linked, b"must not replace a link").is_err());
        assert!(privatefs::is_dir_link(&linked)?);
        privatefs::remove_dir_link(&linked)?;
        #[cfg(unix)]
        {
            let linked = dir.join("linked-file");
            std::os::unix::fs::symlink(&path, &linked)?;
            assert!(private_write(&linked, b"must not touch the target").is_err());
            assert_eq!(fs::read(&path)?, b"new complete content");
            // The existing name fits NAME_MAX; the atomic temporary name cannot fit it.
            let long = dir.join("a".repeat(240));
            privatefs::create_durable(&long, b"old complete content")?;
            assert!(private_write(&long, b"replacement must fail").is_err());
            assert_eq!(fs::read(&long)?, b"old complete content");
        }
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn macos_service_runtime_passes_canonical_web_app_dir() -> Result<()> {
        let dir = std::env::temp_dir()
            .canonicalize()?
            .join(format!("vibeface-macos-web-{}", uuid::Uuid::new_v4()));
        let release = dir.join("releases/one");
        let web = release.join("web");
        let service_dir = dir.join("service-runtime");
        fs::create_dir_all(&web)?;
        fs::create_dir_all(&service_dir)?;
        let current = dir.join("current");
        privatefs::link_dir(&release, &current)?;
        let original = current.join("vibeface-core");
        let service = service_dir.join("vibeface-core");
        assert_eq!(
            resolved_macos_app_dir(&original, &service, &["--data-dir", "/tmp/node"]),
            Some(web.canonicalize()?)
        );
        assert_eq!(resolved_macos_app_dir(&original, &original, &[]), None);
        assert_eq!(
            resolved_macos_app_dir(&original, &service, &["--app-dir", "/custom"]),
            None
        );
        assert_eq!(
            resolved_macos_app_dir(&original, &service, &["--app-dir=/custom"]),
            None
        );
        assert_eq!(
            resolved_macos_app_dir(&original, &service, &["--no-web"]),
            None
        );
        privatefs::remove_dir_link(&current)?;
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
