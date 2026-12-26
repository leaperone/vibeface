use super::Runtime;
use super::codex_server::Link;
use crate::clock::now_ms;
use crate::config::{Config, ManagerSettings};
use crate::discovery::{self, Paths, Target};
use crate::manager::{ManagerConfig, Sdk};
use crate::providers::{
    self, AppServer, AppServerMode, ObservationStatus, Provider, ProviderObservation,
    ProviderReadiness, ProviderRoots, ReadinessEvidence, Role,
};
use crate::tools::{Approval, Execution, ToolOutcome};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NodeSettings {
    pub roots: Vec<PathBuf>,
    pub manager: Option<ManagerSettings>,
}

fn provider_setup(
    provider: Provider,
    local: &providers::Local,
    roots: &ProviderRoots,
) -> Option<Value> {
    if provider == Provider::Codex && local.switches.codex_app_server.mode == AppServerMode::System
    {
        return None;
    }
    let quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
    if provider == Provider::Cursor {
        let unset = vibeface_bridge::agent::CURSOR_AUTH_OVERRIDES
            .map(|name| format!("-u {name}"))
            .join(" ");
        return Some(
            json!({"directory":null,"command":format!("env {unset} {} login",quote(&local.bin(provider).to_string_lossy()))}),
        );
    }
    if provider == Provider::Antigravity {
        return Some(json!({
            "directory": null,
            "command": format!("{} acp --login", quote(&local.bin(provider).to_string_lossy()))
        }));
    }
    if provider == Provider::Claude {
        let bin = quote(&local.bin(provider).to_string_lossy());
        if let Some(dir) = local
            .env
            .get(Provider::Claude)
            .get("CLAUDE_CONFIG_DIR")
            .filter(|value| !value.is_empty())
        {
            return Some(json!({
                "directory": dir,
                "command": format!(
                    "env {} {} auth login",
                    quote(&format!("CLAUDE_CONFIG_DIR={dir}")),
                    bin
                )
            }));
        }
        return Some(json!({
            "directory": null,
            "command": format!("{bin} auth login")
        }));
    }
    let directory = match provider {
        Provider::Codex if local.launches(provider) => &roots.codex_home,
        // A custom endpoint authenticates with its own token; an opencode login adds nothing.
        Provider::Opencode if local.switches.opencode_endpoint.is_some() => return None,
        Provider::Opencode => &roots.opencode,
        Provider::Codex
        | Provider::Claude
        | Provider::Cursor
        | Provider::Pi
        | Provider::Antigravity => return None,
    };
    let mut argv = vec!["env".to_owned()];
    if provider == Provider::Opencode {
        for name in [
            "OPENCODE_CONFIG",
            "OPENCODE_CONFIG_CONTENT",
            "OPENCODE_CLI_CONFIG_CONTENT",
            "OPENCODE_TEST_HOME",
        ] {
            argv.extend(["-u".into(), name.into()]);
        }
    }
    let mut setup_env = roots.env(provider);
    if provider == Provider::Codex
        && let Some(path) = local.launch_env(provider).remove("PATH")
    {
        setup_env.insert("PATH".into(), path);
    }
    argv.extend(
        setup_env
            .into_iter()
            .map(|(name, value)| quote(&format!("{name}={value}"))),
    );
    argv.push(quote(&local.bin(provider).to_string_lossy()));
    argv.extend(match provider {
        Provider::Codex => vec!["login".into()],
        Provider::Opencode => vec!["--standalone".into(), "auth".into(), "login".into()],
        Provider::Claude | Provider::Cursor | Provider::Pi | Provider::Antigravity => {
            unreachable!()
        }
    });
    Some(json!({"directory":directory,"command":argv.join(" ")}))
}

/// One change to a provider; absent fields keep their value. A variable set to a string is set
/// or replaced, set to `null` is removed. Values are never read back.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderChange {
    provider: Provider,
    /// `true` moves the bot to this provider; `false` stops it if it runs here.
    bot: Option<bool>,
    /// Whether this provider executes dispatched work.
    execution: Option<bool>,
    /// The device default model for dispatched work. Empty clears the override.
    execution_model: Option<String>,
    /// The provider's program; empty restores its default.
    bin: Option<PathBuf>,
    /// Which Codex App Server to use.
    app_server: Option<AppServer>,
    /// Completes local program/configuration and required variables without changing uses.
    #[serde(default)]
    connect_local: bool,
    #[serde(default)]
    env: BTreeMap<String, Option<String>>,
    /// opencode's custom model service; `null` removes it and its token.
    #[serde(default, deserialize_with = "present")]
    opencode_endpoint: Option<Option<EndpointChange>>,
    #[serde(default, deserialize_with = "present")]
    pi_endpoint: Option<Option<EndpointChange>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EndpointChange {
    protocol: providers::EndpointProtocol,
    base_url: String,
    models: Vec<String>,
    /// Absent keeps the stored token, `null` removes it.
    #[serde(default, deserialize_with = "present")]
    api_key: Option<Option<String>>,
}

/// Tells a field given as `null` (`Some(None)`) from an absent one (`None`).
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

impl ProviderChange {
    /// Reads a leading `~` in the paths the owner typed as this computer's home folder.
    fn expand(mut self, host: &discovery::Host) -> Self {
        self.bin = self.bin.map(|bin| host.expand(&bin));
        if let Some(socket) = self
            .app_server
            .as_mut()
            .and_then(|server| server.socket.as_mut())
        {
            *socket = host.expand(socket);
        }
        if let Some(Some(home)) = self.env.get_mut(discovery::CODEX_HOME) {
            *home = host.expand(Path::new(home)).to_string_lossy().into_owned();
        }
        self
    }

    /// `default` is the bot a provider starts when none runs yet.
    fn apply(self, target: Target, default: Option<ManagerSettings>) -> Result<()> {
        let provider = self.provider;
        match self.bot {
            Some(true) => {
                ensure!(
                    provider.supports().contains(&Role::Agent),
                    "{} does not run bots here yet",
                    provider.label()
                );
                let mut chosen = target
                    .manager
                    .take()
                    .or(default)
                    .context("no bot to start")?;
                if chosen.provider != provider {
                    chosen.reasoning_effort = None;
                }
                chosen.provider = provider;
                chosen.model = provider.model(&chosen.model);
                *target.manager = Some(chosen);
            }
            Some(false)
                if target
                    .manager
                    .as_ref()
                    .is_some_and(|m| m.provider == provider) =>
            {
                *target.manager = None
            }
            _ => {}
        }
        match self.execution {
            Some(true) => {
                ensure!(
                    provider.supports().contains(&Role::Execution),
                    "{} does not execute dispatched work here yet",
                    provider.label()
                );
                target.local.switches.execution.insert(provider);
            }
            Some(false) => {
                target.local.switches.execution.remove(&provider);
            }
            None => {}
        }
        if let Some(model) = self.execution_model {
            ensure!(
                provider.supports().contains(&Role::Execution),
                "{} does not execute dispatched work here yet",
                provider.label()
            );
            let model = model.trim();
            if model.is_empty() {
                target.local.switches.execution_models.remove(&provider);
            } else {
                let model = provider.model(model);
                crate::model::validate_model(&model)?;
                target
                    .local
                    .switches
                    .execution_models
                    .insert(provider, model);
            }
        }
        if let Some(bin) = self.bin {
            let trimmed = PathBuf::from(bin.to_string_lossy().trim());
            if trimmed.as_os_str().is_empty() {
                target.local.bins.remove(&provider);
            } else {
                providers::validate_bin(provider, &trimmed)?;
                ensure!(
                    provider != Provider::Cursor
                        || !vibeface_bridge::agent::is_cursor_sdk_bridge(&trimmed),
                    "Cursor requires the official agent or cursor-agent CLI"
                );
                target.local.bins.insert(provider, trimmed);
            }
        }
        if let Some(app_server) = self.app_server {
            ensure!(provider == Provider::Codex, "only Codex has an App Server");
            target.local.switches.codex_app_server = app_server;
        }
        let mut env = self.env;
        if let Some(endpoint) = self.opencode_endpoint {
            ensure!(
                provider == Provider::Opencode,
                "only opencode has a custom endpoint"
            );
            let key = providers::OPENCODE_ENDPOINT_KEY.to_owned();
            target.local.switches.opencode_endpoint = match endpoint {
                Some(endpoint) => {
                    if let Some(api_key) = endpoint.api_key {
                        env.insert(key, api_key);
                    }
                    Some(providers::OpencodeEndpoint {
                        protocol: endpoint.protocol,
                        base_url: endpoint.base_url.trim().to_owned(),
                        models: endpoint.models,
                    })
                }
                None => {
                    env.insert(key, None);
                    None
                }
            };
        }
        if let Some(endpoint) = self.pi_endpoint {
            ensure!(
                provider == Provider::Pi,
                "only pi has a Node-owned endpoint"
            );
            let key = providers::PI_ENDPOINT_KEY.to_owned();
            target.local.switches.pi_endpoint = match endpoint {
                Some(endpoint) => {
                    if let Some(api_key) = endpoint.api_key {
                        env.insert(key, api_key);
                    }
                    Some(providers::PiEndpoint {
                        protocol: endpoint.protocol,
                        base_url: endpoint.base_url.trim().to_owned(),
                        models: endpoint.models,
                    })
                }
                None => {
                    env.insert(key, None);
                    None
                }
            };
            if let Some(manager) = target.manager.as_mut()
                && manager.provider == Provider::Pi
            {
                match target.local.switches.pi_endpoint.as_ref() {
                    Some(endpoint)
                        if !endpoint
                            .models
                            .iter()
                            .any(|model| manager.model == format!("vibeface/{model}")) =>
                    {
                        if let Some(model) = endpoint.default_model() {
                            manager.model = model;
                        }
                    }
                    None if manager.model.starts_with("vibeface/") => {
                        manager.model = provider.model("");
                    }
                    _ => {}
                }
            }
        }
        target.local.env.apply(provider, env)
    }
}

impl Runtime {
    pub(crate) async fn agent_configuration_snapshot(
        &self,
    ) -> (NodeSettings, providers::Local, u64) {
        let _configuration = self.config_save.lock().await;
        (
            self.settings_snapshot(),
            self.providers(),
            self.local_permission_epoch
                .load(std::sync::atomic::Ordering::Acquire),
        )
    }

    pub(crate) fn provider_configuration_pending(
        &self,
        provider: Provider,
        local: &providers::Local,
    ) -> bool {
        match provider {
            Provider::Codex => self.codex.configuration_pending(&local.codex_target(true)),
            Provider::Opencode => self
                .opencode
                .configuration_pending(&local.bin(provider), &local.launch_env(provider)),
            Provider::Cursor | Provider::Claude | Provider::Pi | Provider::Antigravity => false,
        }
    }

    /// Whether `provider` waits on a launch change: only the Node's Codex App Server and
    /// `opencode serve` outlive a turn, every other provider starts a process for each one.
    pub(crate) fn provider_launch_pending(
        &self,
        provider: Provider,
        local: &providers::Local,
    ) -> bool {
        match provider {
            Provider::Codex => self.codex.configuration_pending(
                &local.codex_target(
                    self.manager()
                        .is_some_and(|manager| manager.provider == Provider::Codex),
                ),
            ),
            Provider::Opencode => self
                .opencode
                .launch_differs(&local.bin(provider), &local.launch_env(provider)),
            Provider::Cursor | Provider::Claude | Provider::Pi | Provider::Antigravity => false,
        }
    }

    /// Marks a launch lease refused while a launch change waits for running turns and work,
    /// so the job keeps waiting; once applied, a refused lease counts as a failed start.
    fn launch_lease_error(
        &self,
        provider: Provider,
        local: &providers::Local,
        error: anyhow::Error,
    ) -> anyhow::Error {
        if self
            .pending_provider_launches
            .load(std::sync::atomic::Ordering::SeqCst)
            && self.provider_launch_pending(provider, local)
        {
            error.context(crate::scheduler::LaunchPending)
        } else {
            error
        }
    }

    pub(crate) fn providers(&self) -> providers::Local {
        self.providers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The Manager that runs bots on this Node and its provider, if it is on.
    pub(crate) fn manager(&self) -> Option<ManagerSettings> {
        self.settings_snapshot().manager
    }

    /// What a newly chosen bot starts with; the workspace is created when it is chosen.
    fn default_manager(&self, provider: Provider) -> Result<ManagerSettings> {
        let model = if provider == Provider::Pi {
            self.providers()
                .switches
                .pi_endpoint
                .as_ref()
                .and_then(|endpoint| endpoint.default_model())
                .unwrap_or_else(|| provider.model(""))
        } else {
            provider.model("")
        };
        Ok(ManagerSettings {
            provider,
            workspace: self.data_dir.canonicalize()?.join("manager-workspace"),
            model,
            reasoning_effort: None,
            backup: Default::default(),
        })
    }

    /// Creates the default bot workspace when it is missing; it must be a real directory.
    fn ensure_default_workspace(&self, workspace: &Path) -> Result<()> {
        if workspace != self.data_dir.canonicalize()?.join("manager-workspace") {
            return Ok(());
        }
        match std::fs::symlink_metadata(workspace) {
            Ok(metadata) => ensure!(
                metadata.is_dir() && !metadata.file_type().is_symlink(),
                "default manager workspace must be a real directory"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                crate::config::private_dir(workspace)?
            }
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    /// A turn of the bot `settings` describe, in its provider's SDK on this Node. Its tools see
    /// the Node-wide shell environment; the caller adds what belongs to the turn.
    pub(crate) fn manager_config(
        &self,
        settings: ManagerSettings,
        local: &providers::Local,
    ) -> Result<ManagerConfig> {
        ensure!(
            settings.workspace.is_absolute() && settings.workspace.is_dir(),
            "manager workspace must be an existing absolute directory"
        );
        let provider_env = local.launch_env(settings.provider);
        let sdk = match settings.provider {
            Provider::Cursor => Sdk::Cursor {
                bridge: self.cursor.get().cloned(),
                sdk_bin: local.bin(Provider::Cursor),
                owner: None,
                local_store_root: None,
            },
            Provider::Codex if self.codex_uses_app_server() => Sdk::Codex {
                socket: self.codex.socket(),
                launch: Some(std::sync::Arc::new(std::sync::Mutex::new(
                    self.codex
                        .lease(
                            format!("manager:{}", uuid::Uuid::new_v4()),
                            &local.codex_target(true),
                        )
                        .map_err(|error| self.launch_lease_error(Provider::Codex, local, error))?,
                ))),
            },
            Provider::Codex => Sdk::CodexExec {
                bin: local.bin(Provider::Codex),
                exec: self.codex_exec.clone(),
            },
            Provider::Claude => Sdk::Claude {
                bin: local.bin(Provider::Claude),
                processes: self.claude.processes(),
            },
            Provider::Pi => Sdk::Pi {
                bin: local.bin(Provider::Pi),
                pi: self.pi.clone(),
            },
            Provider::Opencode => Sdk::Opencode {
                server: self.opencode.clone(),
                bin: local.bin(Provider::Opencode),
                launch: Some(std::sync::Arc::new(
                    self.opencode
                        .lease(
                            &local.bin(Provider::Opencode),
                            &local.launch_env(Provider::Opencode),
                        )
                        .map_err(|error| {
                            self.launch_lease_error(Provider::Opencode, local, error)
                        })?,
                )),
            },
            Provider::Antigravity => Sdk::Antigravity {
                bin: local.bin(Provider::Antigravity),
                antigravity: self.antigravity.clone(),
            },
        };
        Ok(ManagerConfig {
            sdk,
            workspace: settings.workspace,
            model: settings.model,
            reasoning_effort: settings.reasoning_effort,
            timeout_secs: self.config.timeout_secs,
            custom_tools: BTreeMap::new(),
            tool_cli: None,
            instructions: String::new(),
            tool_env: self.agent_env(),
            tool_token: None,
            provider_env,
            process_started: None,
            restricted: false,
            turn_binding: None,
        })
    }

    pub(crate) async fn prepare_manager_login(&self, config: &mut ManagerConfig) -> Result<()> {
        if let Sdk::Claude { bin, .. } = &config.sdk {
            config.provider_env = self
                .prepare_claude_login_cached(bin, std::mem::take(&mut config.provider_env))
                .await?;
        }
        Ok(())
    }

    /// The variables this Node sets for `provider`, and only that provider.
    pub(crate) fn provider_env(&self, provider: Provider) -> BTreeMap<String, String> {
        self.providers().launch_env(provider)
    }

    pub(crate) async fn refresh_provider_login(&self, provider: Provider) -> Result<()> {
        if provider == Provider::Opencode
            && self
                .pending_provider_launches
                .load(std::sync::atomic::Ordering::SeqCst)
            && self.provider_launch_pending(provider, &self.providers())
        {
            // A deferred `opencode serve` change is applied before its next turn takes a lease.
            self.apply_provider_launches().await?;
        }
        if provider != Provider::Codex {
            return Ok(());
        }
        let local = self.providers();
        ProviderRoots::new(&self.data_dir).prepare_login(provider, &local, &self.host)?;
        let desired = local.codex_target(
            self.manager()
                .is_some_and(|manager| manager.provider == Provider::Codex),
        );
        if self.codex.configuration_pending(&desired) {
            self.pending_provider_launches
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.apply_provider_launches().await?;
        }
        Ok(())
    }

    pub(crate) fn codex_uses_app_server(&self) -> bool {
        matches!(
            self.providers().codex_target(true),
            crate::providers::CodexTarget::System(_)
        )
    }

    pub(crate) async fn manager_backend_ready(&self, provider: Provider) -> bool {
        provider != Provider::Codex || !self.codex_uses_app_server() || self.codex.ready().await
    }

    pub(crate) async fn provider_status(
        &self,
        provider: Provider,
        local: &providers::Local,
        settings: &NodeSettings,
    ) -> Value {
        let configured = local.env.get(provider);
        let launch_env = local.launch_env(provider);
        let roots = ProviderRoots::new(&self.data_dir);
        let runtime_env = roots.env(provider);
        let app_server = &local.switches.codex_app_server;
        let bot = settings
            .manager
            .as_ref()
            .is_some_and(|m| m.provider == provider);
        let execution = local.switches.execution.contains(&provider);
        let roles: Vec<Role> = [(bot, Role::Agent), (execution, Role::Execution)]
            .into_iter()
            .filter_map(|(serves, role)| serves.then_some(role))
            .collect();
        let launches = local.launches(provider);
        let mut issues = Vec::new();
        let bin = local.bin(provider);
        let required = provider.key_variables(&launch_env).unwrap_or_else(|_| {
            issues.push(json!({"code":"config_invalid"}));
            vec![]
        });
        let inherited = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
        let launch_path = launch_env
            .get("PATH")
            .map(std::ffi::OsString::from)
            .or(self.host.path.clone());
        let executable_missing = launches && !discovery::runnable(&bin, launch_path.as_ref());
        let environment_missing = launches
            && required
                .iter()
                .any(|name| !configured.contains_key(name) && !inherited(name));
        let names: BTreeSet<&String> = configured.keys().chain(&required).collect();
        let env: Vec<Value> = names
            .into_iter()
            .filter(|name| !runtime_env.contains_key(*name))
            .map(|name| {
                json!({"name":name,"set":configured.contains_key(name),
                    "inherited":inherited(name),"required":required.contains(name)})
            })
            .collect();
        let link = if provider == Provider::Codex && self.codex_uses_app_server() {
            Some(self.codex.link().await.sanitized())
        } else {
            None
        };
        if !roles.is_empty() {
            if executable_missing {
                issues.push(json!({"code":"bin_missing","path":bin}));
            }
            for name in required.iter().filter(|_| launches) {
                if !configured.contains_key(name) && !inherited(name) {
                    issues.push(json!({"code":"env_missing","name":name}));
                }
            }
            match &link {
                Some(Link::LaunchFailed { reason }) if issues.is_empty() => {
                    issues.push(json!({"code":"launch_failed","detail":reason}))
                }
                Some(Link::NotFound { .. }) => issues.push(json!({"code":"app_server_not_found"})),
                Some(Link::HandshakeFailed { reason, .. }) => {
                    issues.push(json!({"code":"app_server_unreachable","detail":reason}))
                }
                _ => {}
            }
        }
        let probe = self.provider_probe_snapshot(provider).await;
        let model = settings
            .manager
            .as_ref()
            .filter(|manager| manager.provider == provider)
            .map_or("", |manager| manager.model.as_str());
        let mut readiness = probe.readiness(model);
        if let Some(manager) = settings
            .manager
            .as_ref()
            .filter(|manager| manager.provider == provider && !manager.workspace.is_dir())
        {
            issues.push(json!({"code":"workspace_missing","path":manager.workspace}));
            readiness = providers::ProviderProbeReadiness::NeedsSetup {
                issue: providers::ProbeIssue::new(
                    providers::ProbeStage::Launch,
                    providers::ProbeCode::ConfigInvalid,
                ),
            };
        }
        let execution_model = local
            .switches
            .execution_models
            .get(&provider)
            .cloned()
            .unwrap_or_default();
        let execution_readiness = probe.readiness(&execution_model);
        let launchable = if !issues.is_empty() || executable_missing || environment_missing {
            ProviderObservation::new(
                ObservationStatus::Rejected,
                if issues.iter().any(|issue| issue["code"] == "config_invalid") {
                    ReadinessEvidence::ConfigurationInvalid
                } else {
                    ReadinessEvidence::PrerequisitesRejected
                },
            )
        } else {
            match &link {
                Some(Link::Connected { .. }) => ProviderObservation::new(
                    ObservationStatus::Confirmed,
                    ReadinessEvidence::AppServerHandshake,
                ),
                Some(Link::Starting) => ProviderObservation::new(
                    ObservationStatus::Unknown,
                    ReadinessEvidence::AppServerStarting,
                ),
                Some(Link::NotFound { .. } | Link::HandshakeFailed { .. }) => {
                    ProviderObservation::new(
                        ObservationStatus::Rejected,
                        ReadinessEvidence::AppServerUnavailable,
                    )
                }
                Some(Link::LaunchFailed { .. }) => ProviderObservation::new(
                    ObservationStatus::Rejected,
                    ReadinessEvidence::ManagedLaunchFailed,
                ),
                _ => ProviderObservation::new(
                    ObservationStatus::Unknown,
                    ReadinessEvidence::LaunchPrerequisites,
                ),
            }
        };
        let installed =
            discovery::runnable(&bin, launch_path.as_ref()) || self.host.installed(&bin);
        let observed =
            ProviderReadiness::from_prerequisites(installed, launchable).with_probe(&probe, model);
        let state = if roles.is_empty() {
            "off"
        } else {
            readiness.state()
        };
        let codex = provider == Provider::Codex;
        let setup = provider_setup(provider, local, &roots);
        json!({
            "provider":provider, "roles":roles, "supports":provider.supports(),
            "installed":observed.installed.status == ObservationStatus::Confirmed, "bin":bin,
            "descriptor":provider.descriptor(), "observed":observed,
            "app_server":codex.then(|| json!({"mode":app_server.mode,
                "socket":app_server.socket,"link":link})),
            "home":codex.then(|| configured.get(discovery::CODEX_HOME)),
            "sessions":codex.then(|| self.triage.config().codex_sessions),
            "env":env, "state":state, "issues":issues, "probe":probe, "readiness":readiness,
            "execution_model":execution_model, "execution_readiness":execution_readiness,
            "authentication_source":roots.authentication_source(provider, local),
            "setup":setup,
            "endpoint": if provider == Provider::Opencode {
                local.switches.opencode_endpoint.as_ref().map(|endpoint| json!({
                    "protocol":endpoint.protocol,"base_url":endpoint.base_url,
                    "models":endpoint.models,
                    "has_api_key":configured.contains_key(providers::OPENCODE_ENDPOINT_KEY)
                }))
            } else if provider == Provider::Pi {
                local.switches.pi_endpoint.as_ref().map(|endpoint| json!({
                    "protocol":endpoint.protocol,"base_url":endpoint.base_url,
                    "models":endpoint.models,
                    "has_api_key":configured.contains_key(providers::PI_ENDPOINT_KEY)
                }))
            } else { None },
        })
    }

    pub(crate) async fn refresh_provider_status(&self, provider: Provider) -> Value {
        self.probe_provider(provider).await;
        self.provider_status(provider, &self.providers(), &self.settings_snapshot())
            .await
    }

    pub(crate) fn settings_snapshot(&self) -> NodeSettings {
        self.settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) async fn manager_state(&self) -> Option<Value> {
        self.manager_readiness()
            .await
            .map(|readiness| json!(readiness.state()))
    }

    pub(crate) async fn node_settings(&self) -> Result<Value> {
        let settings = self.settings_snapshot();
        let default_provider = if self.providers().switches.pi_endpoint.is_some() {
            Provider::Pi
        } else {
            Provider::Codex
        };
        let default = self.default_manager(default_provider)?;
        let defaults = json!({"workspace":default.workspace});
        let local = self.providers();
        let mut providers = Vec::new();
        for provider in Provider::ALL {
            providers.push(self.provider_status(provider, &local, &settings).await);
        }
        let readiness = settings.manager.as_ref().and_then(|manager| {
            providers
                .iter()
                .find(|status| status["provider"] == manager.provider.name())
                .map(|status| status["readiness"].clone())
        });
        let suggested: Vec<PathBuf> = self
            .host
            .project_folders()
            .into_iter()
            .filter(|folder| !settings.roots.contains(folder))
            .collect();
        let mut response = json!({"settings":settings,"defaults":defaults,
            "readiness":{"manager":readiness},"providers":providers,
            "suggested_roots":suggested});
        response["display_paths"] = json!(self.host.display_paths(&response));
        Ok(response)
    }

    /// Only the owner changes this Node's settings: a management device, or a browser on this
    /// machine through its local session, or the owner over the maintenance socket.
    async fn authorize_settings_write(
        &self,
        subject: &str,
        local_cookie: Option<&str>,
    ) -> Result<()> {
        let view = self.membership_state().await?.project()?;
        if let Some(cookie) = local_cookie {
            let device_id = self.identity.device_id()?;
            view.node(&device_id)?;
            let session = self
                .local_access
                .session(cookie, &device_id, &view.network_id)?;
            ensure!(
                session.device_id == subject,
                "local session identity changed"
            );
        } else if subject != self.identity.device_id()? {
            // Only the maintenance socket's operator session carries this Node's own ID: a
            // client's is the key it proved in the handshake. See `client::operator_call`.
            view.manager(subject)?;
        }
        Ok(())
    }

    /// Chooses or stops the bot on a provider, turns its execution on or off, sets the
    /// provider's program and variables. Launch changes apply to the next turn; disabling a
    /// role revokes it now. This is the only place that decides what each provider is used for.
    /// The variables are written only to this
    /// Node's private file.
    pub(crate) async fn configure_provider(
        &self,
        change: ProviderChange,
        subject: &str,
        local_cookie: Option<&str>,
    ) -> Result<Value> {
        let _save = self.config_save.lock().await;
        let _work = self.maintenance.enter()?;
        self.authorize_settings_write(subject, local_cookie).await?;
        let mut change = change;
        // Tasks reach a device only through its bot (see `authorize_dispatch`), so a provider set
        // to execute them on a device with no bot also runs the bot there.
        if change.execution == Some(true) && change.bot.is_none() && self.manager().is_none() {
            change.bot = Some(true);
        }
        let default = match change.bot {
            Some(true) if self.manager().is_none() => Some(self.default_manager(change.provider)?),
            _ => None,
        };
        let change = change.expand(&self.host);
        let provider = change.provider;
        ensure!(
            !change.connect_local
                || matches!(
                    provider,
                    Provider::Codex | Provider::Claude | Provider::Cursor | Provider::Antigravity
                ),
            "local connection is available for Codex, Claude Code, Cursor and Antigravity"
        );
        let connect = (matches!(
            provider,
            Provider::Codex | Provider::Claude | Provider::Cursor | Provider::Antigravity
        ) && (change.connect_local
            || change.bot == Some(true)
            || change.execution == Some(true)))
        .then(|| discovery::LocalConnect {
            provider,
            explicit_env_names: change.env.keys().cloned().collect(),
        });
        let saved = self
            .write_providers(|target| change.apply(target, default), connect)
            .await;
        drop(_work);
        drop(_save);
        saved?;
        self.apply_provider_launches().await?;
        self.probe_provider(provider).await;
        self.node_settings().await
    }

    /// The one write of this device's provider settings. `edit` changes them; then what a use
    /// that is on still misses is found on this computer and written with them, the
    /// configuration and variables are saved, and what runs on the providers follows. The
    /// caller holds `config_save`. Returns what discovery filled in.
    pub(crate) async fn write_providers(
        &self,
        edit: impl FnOnce(Target) -> Result<()>,
        connect: Option<discovery::LocalConnect>,
    ) -> Result<Paths> {
        let previous = self.providers();
        let mut next = previous.clone();
        let previous_settings = self.settings_snapshot();
        let previous_manager = previous_settings.manager.clone();
        let mut manager = previous_manager.clone();
        let previous_triage = self.triage.config();
        let mut triage = previous_triage.clone();
        edit(Target {
            local: &mut next,
            manager: &mut manager,
            triage: &mut triage,
        })?;
        let codex_agent = manager
            .as_ref()
            .is_some_and(|manager| manager.provider == Provider::Codex);
        next.validate(codex_agent)?;
        let roots = ProviderRoots::new(&self.data_dir);
        roots.apply(&mut next)?;
        let requested = connect.as_ref().map(|connect| connect.provider);
        let codex_config = if requested == Some(Provider::Codex) && next.launches(Provider::Codex) {
            roots.prepare_codex_config(&self.host)?
        } else {
            None
        };
        if let Some(connect) = &connect {
            discovery::complete_local(&mut next, connect, codex_config.as_deref(), &self.host)
                .await?;
        }
        // The edit may have changed the Pi endpoint. Reapply Node-owned roots after the edit so
        // the private models.json and its key reference match the saved provider settings.
        roots.apply(&mut next)?;
        let filled = discovery::missing(
            &Target {
                local: &mut next,
                manager: &mut manager,
                triage: &mut triage,
            },
            requested,
            &self.host,
        )?;
        filled.apply(Target {
            local: &mut next,
            manager: &mut manager,
            triage: &mut triage,
        })?;
        if previous_manager.is_none()
            && let Some(chosen) = &manager
        {
            self.ensure_default_workspace(&chosen.workspace)?;
        }
        triage.validate()?;
        let manager_changed = manager != previous_manager;
        let active = self.manager_controls.lock().await;
        let mut next_settings = previous_settings.clone();
        next_settings.manager = manager.clone();
        self.fence_revoked_permissions(
            &active,
            &previous_settings,
            &next_settings,
            &previous,
            &next,
        )
        .await?;
        let login_created = if requested == Some(Provider::Codex) {
            roots.prepare_login(Provider::Codex, &next, &self.host)?
        } else {
            false
        };
        // In spawn mode the socket is the user's own Codex, which no launch uses.
        let launched = |local: &providers::Local| {
            let mut switches = local.switches.clone();
            if switches.codex_app_server.mode == AppServerMode::Spawn {
                switches.codex_app_server.socket = None;
            }
            switches
        };
        let launches_changed = codex_config.is_some()
            || login_created
            || manager_changed
            || launched(&next) != launched(&previous)
            || next.bins != previous.bins
            || next.env != previous.env;
        if !launches_changed && triage == previous_triage && next.switches == previous.switches {
            return Ok(filled);
        }
        let mut configuration = Config::load(&self.data_dir)?;
        configuration.manager = manager.clone();
        configuration.providers = next.switches.clone();
        configuration.bins = next.bins.clone();
        configuration.triage = triage.clone();
        configuration.provider_env = next.env.clone();
        if let Some(projected) = &codex_config {
            configuration.codex_config = Some(projected.clone());
        }
        configuration.save_and_publish(&self.data_dir, || {
            if !filled.is_empty() {
                tracing::info!(event = "providers.discovered", filled = ?filled.names(), "filled missing provider paths from this computer");
            }
            self.settings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .manager = manager;
            self.codex.set_user_socket(next.user_codex_socket());
            *self.providers.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = next;
            if triage != previous_triage {
                self.triage.set_config(triage);
            }
            if codex_config.is_some() || login_created {
                self.codex.configuration_changed();
            }
            if launches_changed {
                self.provider_probes
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clear();
                self.invalidate_claude_auth_cache();
                if let Some(cursor) = self.cursor.get() {
                    cursor.invalidate_auth_cache();
                }
                self.pending_provider_launches
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            self.schedule_wakeup.notify_one();
        })?;
        drop(active);
        Ok(filled)
    }

    pub(crate) async fn apply_provider_launches(&self) -> Result<bool> {
        use std::sync::atomic::Ordering::SeqCst;
        let _save = self.config_save.lock().await;
        if !self.pending_provider_launches.load(SeqCst) {
            return Ok(true);
        }
        let active = self.manager_controls.lock().await;
        if !active.is_empty() || self.triage.turn.try_lock().is_err() {
            return Ok(false);
        }
        let busy = self
            .store
            .call("settings.busy_provider_work", move |store| {
                let busy_work: Vec<Option<String>> = store
                    .work_records()?
                    .into_iter()
                    .filter(|work| {
                        matches!(
                            work.kind,
                            crate::model::WorkKind::Agent(Provider::Codex | Provider::Opencode)
                        ) && !work.state.finished()
                    })
                    .map(|work| work.state.thread().map(str::to_owned))
                    .collect();
                let busy_job = store.scheduler_jobs_all()?.iter().any(|job| {
                    matches!(
                        job.state.name(),
                        "claimed" | "running" | "cancelling" | "reconciling" | "steering"
                    )
                });
                Ok((busy_work, busy_job))
            })
            .await;
        match busy {
            // Work on the user's own Codex does not run on the Node's App Server.
            Ok((works, false))
                if works.iter().all(|thread| {
                    thread
                        .as_deref()
                        .is_some_and(|thread| self.codex.user_thread(thread).is_some())
                }) => {}
            Ok(_) => return Ok(false),
            Err(error) => return Err(error),
        }
        if let Some(projected) = Config::load(&self.data_dir)?.codex_config
            && ProviderRoots::new(&self.data_dir).publish_codex_config(&projected)?
        {
            self.codex.configuration_changed();
        }
        let local = self.providers();
        let codex_agent = self
            .manager()
            .is_some_and(|manager| manager.provider == Provider::Codex);
        self.codex.retarget(local.codex_target(codex_agent));
        self.opencode.set_launch(
            local.bin(Provider::Opencode),
            local.launch_env(Provider::Opencode),
        );
        self.pending_provider_launches.store(false, SeqCst);
        self.schedule_wakeup.notify_one();
        Ok(true)
    }

    /// Adds folders work may run in; the caller holds `config_save`.
    fn add_roots(&self, roots: &[PathBuf]) -> Result<()> {
        let mut next = self.settings_snapshot().roots;
        for root in roots {
            ensure!(
                root.is_absolute() && root.is_dir(),
                "project root must be an existing absolute directory"
            );
            next.push(root.canonicalize().context("project root does not exist")?);
        }
        next.sort();
        next.dedup();
        ensure!(next.len() <= 128, "at most 128 project roots are allowed");
        let mut configuration = Config::load(&self.data_dir)?;
        configuration.roots = next.clone();
        configuration.save_and_publish(&self.data_dir, || {
            self.settings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .roots = next;
            self.schedule_wakeup.notify_one();
        })
    }

    /// Saves the folders and the current bot's details. Whether the bot runs, and on
    /// which provider, is chosen only through `configure_provider`.
    pub(crate) async fn configure_node(
        &self,
        mut settings: NodeSettings,
        subject: &str,
        local_cookie: Option<&str>,
    ) -> Result<Value> {
        let _save = self.config_save.lock().await;
        let _work = self.maintenance.enter()?;
        self.authorize_settings_write(subject, local_cookie).await?;
        let directory = &self.data_dir;
        let previous = self.settings_snapshot();
        let current = previous.manager.as_ref().map(|m| m.provider);
        ensure!(
            settings.manager.as_ref().map(|m| m.provider) == current,
            "choose the bot with configure_provider"
        );
        ensure!(
            settings.roots.len() <= 128,
            "at most 128 project roots are allowed"
        );
        for root in &mut settings.roots {
            *root = self.host.expand(root);
            ensure!(
                root.is_absolute(),
                "project root must be an existing absolute directory"
            );
            if !previous.roots.contains(root) {
                *root = root.canonicalize().context("project root does not exist")?;
                ensure!(root.is_dir(), "project root must be a directory");
            }
        }
        settings.roots.sort();
        settings.roots.dedup();
        if let Some(manager) = &mut settings.manager {
            manager
                .provider
                .validate_reasoning_effort(manager.reasoning_effort.as_deref())?;
            manager.backup.validate()?;
            manager.workspace = self.host.expand(&manager.workspace);
            ensure!(
                manager.workspace.is_absolute(),
                "manager workspace must be an existing absolute directory"
            );
            ensure!(
                manager.model.len() <= 256 && !manager.model.chars().any(char::is_control),
                "invalid manager model"
            );
            ensure!(
                !manager.provider.needs_model() || !manager.model.trim().is_empty(),
                "{} requires a model",
                manager.provider.label()
            );
            if previous
                .manager
                .as_ref()
                .is_none_or(|saved| saved.workspace != manager.workspace)
            {
                manager.workspace = manager
                    .workspace
                    .canonicalize()
                    .context("manager workspace does not exist")?;
                ensure!(
                    manager.workspace.is_dir(),
                    "manager workspace must be a directory"
                );
            }
        }
        let active = self.manager_controls.lock().await;
        let providers = self.providers();
        self.fence_revoked_permissions(&active, &previous, &settings, &providers, &providers)
            .await?;
        let mut configuration = Config::load(directory)?;
        configuration.manager = settings.manager.clone();
        configuration.roots = settings.roots.clone();
        let manager_changed = previous.manager != settings.manager;
        configuration.save_and_publish(directory, || {
            *self
                .settings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = settings;
            if manager_changed {
                self.provider_probes
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clear();
                self.invalidate_claude_auth_cache();
                if let Some(cursor) = self.cursor.get() {
                    cursor.invalidate_auth_cache();
                }
                self.pending_provider_launches
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            self.schedule_wakeup.notify_one();
        })?;
        drop(active);
        drop(_work);
        drop(_save);
        if manager_changed {
            self.apply_provider_launches().await?;
            if let Some(manager) = self.manager() {
                self.probe_provider(manager.provider).await;
            }
        }
        self.schedule_wakeup.notify_one();
        self.node_settings().await
    }
}

/// The answer that lets a proposal be written; any other answer writes nothing.
pub(crate) const ALLOW: &str = "允许";
const DENY: &str = "不允许";
const MAX_PROPOSALS: usize = 64;

/// Provider paths a bot asked the user to allow on this device, and what came of it.
pub(crate) struct Proposal {
    conversation: String,
    paths: Paths,
    /// Folders to add to the ones work may run in.
    roots: Vec<PathBuf>,
}

/// Reserved before changing private settings. A restart or an interrupted apply
/// can observe the reservation but cannot replay the user's previous approval.
#[derive(Serialize, Deserialize)]
#[serde(tag = "state", content = "result", rename_all = "snake_case")]
enum ProviderApplication {
    Declined(Value),
    Unconfirmed(String),
    Applied(Value),
}

impl ProviderApplication {
    fn result(self) -> Result<ToolOutcome> {
        match self {
            Self::Declined(value) => Ok(Execution::NotStarted.with(Approval::Denied).result(value)),
            Self::Unconfirmed(reason) => Err(Execution::Unknown
                .with(Approval::Allowed)
                .failure(anyhow::anyhow!(reason))),
            Self::Applied(value) => Ok(Execution::Applied.with(Approval::Allowed).result(value)),
        }
    }

    fn existing(store: &crate::store::Store, key: &str) -> Result<Option<Self>> {
        use rusqlite::OptionalExtension;
        let value: Option<String> = store
            .connection
            .query_row(
                "SELECT value FROM identity_meta WHERE key=?",
                [key],
                |row| row.get(0),
            )
            .optional()?;
        value
            .map(|value| serde_json::from_str(&value))
            .transpose()
            .map_err(Into::into)
    }
}

fn provider_approval(question: &Value) -> Approval {
    match question["answer"]["text"].as_str().map(str::trim) {
        Some(ALLOW) => Approval::Allowed,
        Some(_) => Approval::Denied,
        None => Approval::Pending,
    }
}

/// What a bot proposes: paths it found itself, each optional.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProposalInput {
    #[serde(default)]
    execution: BTreeSet<Provider>,
    codex_home: Option<PathBuf>,
    app_server_socket: Option<PathBuf>,
    codex_sessions: Option<PathBuf>,
    #[serde(default)]
    bins: BTreeMap<Provider, PathBuf>,
    #[serde(default)]
    roots: Vec<PathBuf>,
}

impl ProposalInput {
    /// Existing folders, as `configure_node` stores them.
    fn roots(&mut self) -> Result<Vec<PathBuf>> {
        ensure!(self.roots.len() <= 16, "propose at most 16 roots at once");
        let mut roots = std::mem::take(&mut self.roots)
            .into_iter()
            .map(|root| {
                ensure!(
                    root.is_absolute() && root.as_os_str().len() <= 1024 && root.is_dir(),
                    "roots must be absolute folders that exist on this device"
                );
                Ok(root.canonicalize()?)
            })
            .collect::<Result<Vec<_>>>()?;
        roots.sort();
        roots.dedup();
        Ok(roots)
    }

    fn paths(self) -> Result<Paths> {
        ensure!(
            self.codex_home.is_none(),
            "the Codex runtime directory is owned by this Node"
        );
        let existing = |path: Option<PathBuf>, what: &str, kind: fn(&Path) -> bool| {
            path.map(|path| {
                ensure!(
                    path.is_absolute() && path.as_os_str().len() <= 1024 && kind(&path),
                    "{what} must be an absolute path that exists on this device"
                );
                Ok(path)
            })
            .transpose()
        };
        for provider in &self.execution {
            ensure!(
                provider.supports().contains(&Role::Execution),
                "{} does not execute dispatched work here yet",
                provider.label()
            );
        }
        Ok(Paths {
            execution: self.execution,
            app_server_socket: existing(self.app_server_socket, "app_server_socket", |path| {
                path.symlink_metadata().is_ok()
            })?,
            codex_home: None,
            bins: self
                .bins
                .into_iter()
                .map(|(provider, bin)| {
                    ensure!(
                        bin.is_absolute()
                            && bin.as_os_str().len() <= 1024
                            && discovery::runnable(&bin, None),
                        "bins.{} must be an absolute path that exists on this device",
                        provider.name()
                    );
                    Ok((provider, bin))
                })
                .collect::<Result<_>>()?,
            codex_sessions: existing(self.codex_sessions, "codex_sessions", Path::is_dir)?,
        })
    }
}

impl Runtime {
    /// Resolves what a bot proposes against this device's settings, then asks the user in the
    /// bot's chat. Nothing is written until `apply_provider_config` finds the user allowed it.
    pub(crate) async fn propose_provider_config(
        &self,
        network: &str,
        scope: &str,
        trigger: &str,
        input: Value,
    ) -> Result<ToolOutcome> {
        let mut input =
            serde_json::from_value::<ProposalInput>(input).context("invalid provider proposal")?;
        let current = self.settings_snapshot().roots;
        let asked_roots = !input.roots.is_empty();
        let roots: Vec<PathBuf> = input
            .roots()?
            .into_iter()
            .filter(|root| !current.contains(root))
            .collect();
        let given = input.paths()?;
        let codex = (given.is_empty() && !asked_roots)
            || given
                .execution
                .iter()
                .any(|provider| *provider == Provider::Codex)
            || given.app_server_socket.is_some()
            || given.codex_sessions.is_some();
        let (mut local, mut manager, mut triage) = (
            self.providers(),
            self.settings_snapshot().manager,
            self.triage.config(),
        );
        given.apply(Target {
            local: &mut local,
            manager: &mut manager,
            triage: &mut triage,
        })?;
        let found = discovery::missing(
            &Target {
                local: &mut local,
                manager: &mut manager,
                triage: &mut triage,
            },
            codex.then_some(Provider::Codex),
            &self.host,
        )?;
        let (mut local, mut manager, mut triage) = (
            self.providers(),
            self.settings_snapshot().manager,
            self.triage.config(),
        );
        let paths = given.or(found).changes(&Target {
            local: &mut local,
            manager: &mut manager,
            triage: &mut triage,
        });
        if paths.is_empty() && roots.is_empty() {
            return Ok(Execution::NotStarted.result(json!({"status":"unchanged"})));
        }
        let device = self.identity.device_id()?;
        let question_id = format!(
            "q-{}",
            &crate::crypto::digest(
                [
                    device.as_str(),
                    scope,
                    trigger,
                    &serde_json::to_string(&(&paths, &roots))?
                ]
                .join("\0")
                .as_bytes()
            )[..32]
        );
        let body = crate::model::EventBody::QuestionAsked {
            question_id: question_id.clone(),
            target: {
                let network = network.to_owned();
                let scope = scope.to_owned();
                let trigger = trigger.to_owned();
                self.store
                    .call("settings.trigger_input_target", move |store| {
                        store.trigger_input_target(&network, &scope, &trigger)
                    })
                    .await
            }?,
            attention: crate::model::AttentionRequest {
                kind: crate::model::AttentionKind::Approval,
                device_id: Some(device.clone()),
            },
            severity: crate::model::Severity::Attention,
            text: self.proposal_text(&paths, &roots),
            choices: [ALLOW, DENY].map(crate::model::Choice::plain).into(),
            about: crate::model::Subject {
                node: device,
                agent: None,
                session_id: format!("provider-setup-{}", &question_id[2..18]),
                cwd: String::new(),
                summary: "Bot 与任务".into(),
                request_id: None,
            },
        };
        let mut proposals = self.provider_proposals.lock().await;
        let (standing, written) = {
            let identity = self.identity.to_owned();
            let network = network.to_owned();
            let scope = scope.to_owned();
            self.store
                .tool_transaction("settings.ask", move |store| {
                    store.ask(&identity, &network, &scope, body, now_ms())
                })
                .await
        }?;
        if let Some(event) = &written {
            tracing::info!(event = "question.asked", conversation_id = scope, question_id, filled = ?paths.names(), roots = roots.len(), "provider paths proposed");
            self.publish_changed(network, scope, super::Changed::Event(&event.hash));
        }
        if proposals.len() >= MAX_PROPOSALS && !proposals.contains_key(&question_id) {
            proposals.clear();
        }
        proposals
            .entry(question_id.clone())
            .or_insert_with(|| Proposal {
                conversation: scope.into(),
                paths: paths.clone(),
                roots: roots.clone(),
            });
        let shown: Vec<String> = roots.iter().map(|root| self.host.display(root)).collect();
        Ok(Execution::NotStarted
            .with(provider_approval(&standing))
            .result(
                json!({"status":"asked","question_id":question_id,"proposed":paths,"roots":shown}),
            ))
    }

    /// One line per setting the card asks about. Paths are shortened so the full ones stay on
    /// this computer; the card is a shared record.
    fn proposal_text(&self, paths: &Paths, roots: &[PathBuf]) -> String {
        let shown = |path: &PathBuf| self.host.display(path);
        let only_folder = paths.is_empty() && roots.len() == 1;
        let mut lines = vec![if !paths.execution.is_empty() {
            let names: Vec<&str> = paths
                .execution
                .iter()
                .map(|provider| provider.label())
                .collect();
            format!("要让这个节点用 {} 执行任务吗？", names.join("、"))
        } else if only_folder {
            format!("要让 Bot 在 {} 里工作吗？", shown(&roots[0]))
        } else if paths.is_empty() {
            "要让 Bot 在这些文件夹里工作吗？".to_owned()
        } else {
            "要改这个节点的这些 AI 设置吗？".to_owned()
        }];
        if let Some(socket) = &paths.app_server_socket {
            lines.push(match self.providers().switches.codex_app_server.mode {
                AppServerMode::System => format!("连接已在运行的 Codex：{}", shown(socket)),
                AppServerMode::Spawn => format!("回复送进你自己的 Codex 会话：{}", shown(socket)),
            });
        }
        let named = [
            ("Codex 目录", &paths.codex_home),
            ("会话目录", &paths.codex_sessions),
        ];
        for (label, path) in named {
            if let Some(path) = path {
                lines.push(format!("{label}：{}", shown(path)));
            }
        }
        for (provider, bin) in &paths.bins {
            lines.push(format!("{} 程序：{}", provider.label(), shown(bin)));
        }
        for root in roots.iter().filter(|_| !only_folder) {
            lines.push(format!("可用文件夹：{}", shown(root)));
        }
        let mut text = crate::logging::scrub(&lines.join("\n"));
        while text.len() > 1024 {
            text.pop();
        }
        text
    }

    async fn reserve_provider_application(
        &self,
        key: &str,
        first: &ProviderApplication,
    ) -> Result<Option<ProviderApplication>> {
        let encoded = serde_json::to_string(first)?;
        let reserve_key = key.to_owned();
        self.store
            .tool_transaction("settings.reserve_provider_application", move |store| {
                let created = store.connection.execute(
                    "INSERT OR IGNORE INTO identity_meta(key,value) VALUES(?1,?2)",
                    rusqlite::params![reserve_key, encoded],
                )?;
                if created == 1 {
                    Ok(None)
                } else {
                    Ok(Some(
                        ProviderApplication::existing(store, &reserve_key)?
                            .context("provider application reservation disappeared")?,
                    ))
                }
            })
            .await
    }

    /// Writes a proposal once the user's answer to its card allows it, through the same path
    /// as Settings. A second call returns the first outcome.
    pub(crate) async fn apply_provider_config(
        &self,
        network: &str,
        scope: &str,
        question_id: &str,
    ) -> Result<ToolOutcome> {
        let proposals = self.provider_proposals.lock().await;
        let key = format!(
            "provider-apply:{}",
            serde_json::to_string(&(network, scope, question_id))?
        );
        let read_key = key.clone();
        if let Some(saved) = self
            .store
            .call("settings.provider_application", move |store| {
                ProviderApplication::existing(store, &read_key)
            })
            .await
            .map_err(crate::tools::uncertain)?
        {
            return saved.result();
        }
        let proposal = proposals.get(question_id).context(
            "this device holds no proposal with that question_id; after a restart, propose it again",
        )?;
        ensure!(
            proposal.conversation == scope,
            "the proposal was made in another conversation"
        );
        let question = {
            let network = network.to_owned();
            let question_id = question_id.to_owned();
            self.store
                .call("settings.question", move |store| {
                    store.question(&network, &question_id)
                })
                .await
        }?
        .context("the proposal's question is missing")?;
        match provider_approval(&question) {
            Approval::Allowed => {}
            Approval::Denied => {
                let denied = ProviderApplication::Declined(
                    json!({"status":"declined","question_id":question_id,
                    "answer":question["answer"]["text"].as_str().map(str::trim)}),
                );
                return self
                    .reserve_provider_application(&key, &denied)
                    .await?
                    .unwrap_or(denied)
                    .result();
            }
            _ => {
                return Err(Execution::NotStarted.with(Approval::Pending).failure(
                    anyhow::anyhow!(
                        "the user has not answered yet; apply it in the turn their answer starts"
                    ),
                ));
            }
        }
        let _save = self.config_save.lock().await;
        let _work = self.maintenance.enter()?;
        let pending = ProviderApplication::Unconfirmed("the approved settings may already have changed; check local Settings before making a new proposal".into());
        if let Some(saved) = self.reserve_provider_application(&key, &pending).await? {
            return saved.result();
        }
        let apply = async {
            let paths = proposal.paths.clone();
            let filled = if paths.is_empty() {
                Paths::default()
            } else {
                self.write_providers(|target| paths.apply(target), None)
                    .await?
            };
            if !proposal.roots.is_empty() {
                self.add_roots(&proposal.roots)?;
            }
            tracing::info!(event = "providers.applied", question_id, applied = ?paths.names(), roots = proposal.roots.len(), "provider paths the user allowed were written");
            Ok::<_,anyhow::Error>(json!({"status":"applied","question_id":question_id,"applied":paths.names(),"roots_added":proposal.roots.len(),"also_filled":filled.names()}))
        }.await;
        let saved = match apply {
            Ok(value) => ProviderApplication::Applied(value),
            Err(error) => {
                ProviderApplication::Unconfirmed(crate::logging::scrub(&format!("{error:#}")))
            }
        };
        let encoded = serde_json::to_string(&saved)?;
        self.store
            .call("settings.finish_provider_application", move |store| {
                let updated = store.connection.execute(
                    "UPDATE identity_meta SET value=?1 WHERE key=?2",
                    rusqlite::params![encoded, key],
                )?;
                ensure!(updated == 1, "provider application reservation disappeared");
                Ok(())
            })
            .await
            .map_err(|error| Execution::Unknown.with(Approval::Allowed).failure(error))?;
        saved.result()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::runtime::test_support::initialize_node;
    use std::os::unix::fs::PermissionsExt as _;

    #[tokio::test]
    async fn local_source_failure_keeps_private_configuration_and_running_launch() -> Result<()> {
        for full_environment in [false, true] {
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../.artifacts")
                .join(format!("local-settings-failure-{}", uuid::Uuid::new_v4()));
            crate::config::private_dir(&dir)?;
            let bin = dir.join("codex");
            std::fs::write(&bin, "#!/bin/sh\nexit 1\n")?;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700))?;
            let mut config = Config::local("127.0.0.1:0".parse()?, vec![], false);
            config.providers.execution = [Provider::Codex].into();
            config.bins.insert(Provider::Codex, bin.clone());
            config.bins.insert(Provider::Cursor, bin);
            initialize_node(&dir, &config, &crate::crypto::LocalIdentity::generate())?;
            if full_environment {
                let mut env = providers::ProviderEnv::default();
                env.apply(
                    Provider::Codex,
                    (0..63)
                        .map(|index| (format!("FIXTURE_{index}"), Some("synthetic-value".into())))
                        .collect(),
                )?;
                config.provider_env = env;
                config.save(&dir)?;
            }
            let mut node = Runtime::open(&dir).await?;
            let source = dir.join("source");
            std::fs::create_dir_all(&source)?;
            std::fs::write(
                source.join("config.toml"),
                "model_provider='fixture'\n[model_providers.fixture]\nenv_key='FIXTURE_CONNECT_KEY'\n",
            )?;
            node.host.codex_home = Some(source);
            node.host.inherited_env.insert(
                "FIXTURE_CONNECT_KEY".into(),
                if full_environment {
                    "synthetic-key".into()
                } else {
                    "x".repeat(4097)
                },
            );
            let previous = node.providers();
            let saved_configuration = std::fs::read(dir.join("config.json"))?;
            let launch = previous.codex_target(false);
            assert!(!node.codex.configuration_pending(&launch));
            let target = ProviderRoots::new(&dir).codex_home.join("config.toml");
            let error = {
                let _save = node.config_save.lock().await;
                node.write_providers(
                    |_| Ok(()),
                    Some(discovery::LocalConnect {
                        provider: Provider::Codex,
                        explicit_env_names: BTreeSet::new(),
                    }),
                )
                .await
                .err()
                .context("invalid source must fail")?
            };
            assert!(error.is::<discovery::LocalSourceError>());
            assert!(
                !target.exists(),
                "a failed source must not publish prospective configuration"
            );
            assert!(node.providers().env == previous.env);
            assert!(node.providers().codex_target(false) == launch);
            assert_eq!(std::fs::read(dir.join("config.json"))?, saved_configuration);
            assert!(
                !node
                    .pending_provider_launches
                    .load(std::sync::atomic::Ordering::SeqCst)
            );
            assert!(!node.codex.configuration_pending(&launch));
            for provider in [Some(Provider::Cursor), None] {
                let _save = node.config_save.lock().await;
                node.write_providers(
                    |_| Ok(()),
                    provider.map(|provider| discovery::LocalConnect {
                        provider,
                        explicit_env_names: BTreeSet::new(),
                    }),
                )
                .await?;
                assert!(
                    !target.exists(),
                    "unrelated writes must not publish Codex configuration"
                );
                assert!(node.providers().env == previous.env);
                assert!(node.providers().codex_target(false) == launch);
                assert_eq!(std::fs::read(dir.join("config.json"))?, saved_configuration);
                assert!(
                    !node
                        .pending_provider_launches
                        .load(std::sync::atomic::Ordering::SeqCst)
                );
                assert!(!node.codex.configuration_pending(&launch));
            }
            node.host
                .inherited_env
                .insert("FIXTURE_CONNECT_KEY".into(), "synthetic-key".into());
            {
                let _save = node.config_save.lock().await;
                node.write_providers(
                    |target| {
                        target.local.env.apply(
                            Provider::Codex,
                            BTreeMap::from([("FIXTURE_0".into(), None)]),
                        )
                    },
                    Some(discovery::LocalConnect {
                        provider: Provider::Codex,
                        explicit_env_names: BTreeSet::new(),
                    }),
                )
                .await?;
            }
            assert!(!target.exists());
            assert!(Config::load(&dir)?.codex_config.is_some());
            assert_eq!(
                node.providers().env.get(Provider::Codex)["FIXTURE_CONNECT_KEY"],
                "synthetic-key"
            );
            assert!(
                node.pending_provider_launches
                    .load(std::sync::atomic::Ordering::SeqCst)
            );
            assert!(node.apply_provider_launches().await?);
            assert!(target.is_file());
            drop(node);
            std::fs::remove_dir_all(dir)?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn config_only_local_connection_invalidates_probe_and_waits_for_an_idle_runtime()
    -> Result<()> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("local-settings-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let mut config = Config::local("127.0.0.1:0".parse()?, vec![], false);
        config.providers.execution.clear();
        initialize_node(&dir, &config, &crate::crypto::LocalIdentity::generate())?;
        let mut node = Runtime::open(&dir).await?;
        let source = dir.join("source");
        std::fs::create_dir_all(&source)?;
        std::fs::write(source.join("config.toml"), "model='fixture-model'\n")?;
        node.host.codex_home = Some(source);
        let initial = node.provider_probe_snapshot(Provider::Codex).await;
        let active = node.triage.turn.lock().await;
        {
            let _save = node.config_save.lock().await;
            node.write_providers(
                |_| Ok(()),
                Some(discovery::LocalConnect {
                    provider: Provider::Codex,
                    explicit_env_names: BTreeSet::new(),
                }),
            )
            .await?;
        }
        let target = ProviderRoots::new(&dir).codex_home.join("config.toml");
        assert!(!target.exists());
        assert_eq!(
            toml::from_str::<toml::Value>(
                Config::load(&dir)?
                    .codex_config
                    .as_deref()
                    .context("saved Codex configuration")?
            )?["model"]
                .as_str(),
            Some("fixture-model")
        );
        let changed = node.provider_probe_snapshot(Provider::Codex).await;
        assert_ne!(initial.config_id, changed.config_id);
        assert!(!node.apply_provider_launches().await?);
        node.pending_provider_launches
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let local = node.providers();
        assert!(node.provider_launch_pending(Provider::Codex, &local));
        for provider in [Provider::Pi, Provider::Claude, Provider::Cursor] {
            assert!(
                !node.provider_launch_pending(provider, &local),
                "{provider:?} starts a process per turn, so a deferred launch does not hold it"
            );
        }
        assert!(
            node.codex
                .configuration_pending(&node.providers().codex_target(false))
        );
        drop(active);
        assert!(node.apply_provider_launches().await?);
        assert!(target.is_file());
        assert!(
            !node
                .codex
                .configuration_pending(&node.providers().codex_target(false))
        );
        assert!(node.manager().is_none() && node.providers().switches.execution.is_empty());
        node.pending_provider_launches
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let local = node.providers();
        for provider in [Provider::Codex, Provider::Opencode] {
            assert!(
                !node.provider_launch_pending(provider, &local),
                "{provider:?} waits only on a change to its own launch, not on another provider's"
            );
        }
        node.pending_provider_launches
            .store(false, std::sync::atomic::Ordering::SeqCst);
        {
            let _save = node.config_save.lock().await;
            node.write_providers(
                |_| Ok(()),
                Some(discovery::LocalConnect {
                    provider: Provider::Codex,
                    explicit_env_names: BTreeSet::new(),
                }),
            )
            .await?;
        }
        assert!(
            !node
                .pending_provider_launches
                .load(std::sync::atomic::Ordering::SeqCst)
        );
        assert_eq!(
            changed.config_id,
            node.provider_probe_snapshot(Provider::Codex)
                .await
                .config_id
        );
        drop(node);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    /// While the Node starts its own App Server the socket is the user's own Codex, which no
    /// launch uses: changing it is saved and leaves no launch change waiting for work to end.
    #[tokio::test]
    async fn the_users_own_codex_socket_is_no_launch_change() -> Result<()> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("user-codex-socket-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let mut config = Config::local("127.0.0.1:0".parse()?, vec![], false);
        config.providers.execution.clear();
        initialize_node(&dir, &config, &crate::crypto::LocalIdentity::generate())?;
        let node = Runtime::open(&dir).await?;
        assert_eq!(
            node.providers().switches.codex_app_server.mode,
            AppServerMode::Spawn
        );
        for socket in [Some(PathBuf::from("/fixture/user.sock")), None] {
            {
                let _save = node.config_save.lock().await;
                node.write_providers(
                    |target| {
                        target.local.switches.codex_app_server.socket = socket.clone();
                        Ok(())
                    },
                    None,
                )
                .await?;
            }
            assert_eq!(
                Config::load(&dir)?.providers.codex_app_server.socket,
                socket
            );
            assert_eq!(node.providers().user_codex_socket(), socket);
            assert!(
                !node
                    .pending_provider_launches
                    .load(std::sync::atomic::Ordering::SeqCst)
            );
        }
        drop(node);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn committed_provider_settings_recover_after_projection_failure() -> Result<()> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!(
                "configuration-publication-{}",
                uuid::Uuid::new_v4()
            ));
        crate::config::private_dir(&dir)?;
        let mut configuration = Config::local("127.0.0.1:0".parse()?, vec![], false);
        configuration.providers.execution.clear();
        initialize_node(
            &dir,
            &configuration,
            &crate::crypto::LocalIdentity::generate(),
        )?;
        let mut node = Runtime::open(&dir).await?;
        let source = dir.join("source");
        crate::config::private_dir(&source)?;
        std::fs::write(source.join("config.toml"), "model='fixture-model'\n")?;
        node.host.codex_home = Some(source);
        {
            let _save = node.config_save.lock().await;
            node.write_providers(
                |target| {
                    target
                        .local
                        .bins
                        .insert(Provider::Codex, "/fixture/codex".into());
                    target.local.env.apply(
                        Provider::Codex,
                        [("FIXTURE_API_KEY".into(), Some("synthetic-key".into()))].into(),
                    )
                },
                Some(discovery::LocalConnect {
                    provider: Provider::Codex,
                    explicit_env_names: BTreeSet::new(),
                }),
            )
            .await?;
        }
        let saved = Config::load(&dir)?;
        let bytes = std::fs::read(dir.join("config.json"))?;
        assert!(saved.provider_env == node.providers().env);
        assert_eq!(saved.bins, node.providers().bins);
        let roots = ProviderRoots::new(&dir);
        let detached = dir.join("detached-codex-home");
        std::fs::rename(&roots.codex_home, &detached)?;
        std::fs::write(&roots.codex_home, "publication-blocker")?;
        assert!(node.apply_provider_launches().await.is_err());
        assert!(
            node.pending_provider_launches
                .load(std::sync::atomic::Ordering::SeqCst)
        );
        assert!(saved.provider_env == node.providers().env);
        assert_eq!(std::fs::read(dir.join("config.json"))?, bytes);
        std::fs::remove_file(&roots.codex_home)?;
        std::fs::rename(detached, &roots.codex_home)?;
        drop(node);
        let restarted = Runtime::open(&dir).await?;
        assert!(restarted.providers().env == saved.provider_env);
        assert_eq!(restarted.providers().bins, saved.bins);
        assert_eq!(
            std::fs::read_to_string(roots.codex_home.join("config.toml"))?,
            saved.codex_config.context("saved projection")?
        );
        assert_eq!(std::fs::read(dir.join("config.json"))?, bytes);
        drop(restarted);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn opencode_endpoint_token_is_private_and_write_only() -> Result<()> {
        let (node, admin, dir) = super::super::test_support::node().await?;
        let owner = admin.device_id()?;
        let endpoint = |api_key: Option<Value>| {
            let mut endpoint = json!({"protocol":"openai_compatible",
                "base_url":"http://127.0.0.1:11434/v1","models":["model-a"]});
            if let Some(api_key) = api_key {
                endpoint["api_key"] = api_key;
            }
            endpoint
        };
        let configure = |endpoint: Value| {
            let node = &node;
            let owner = &owner;
            async move {
                node.configure_provider(
                    serde_json::from_value(
                        json!({"provider":"opencode","opencode_endpoint":endpoint}),
                    )?,
                    owner,
                    None,
                )
                .await
            }
        };
        let field = |settings: &Value, name: &str| {
            settings["providers"]
                .as_array()
                .and_then(|all| all.iter().find(|status| status["provider"] == "opencode"))
                .map(|status| status[name].clone())
                .unwrap_or_default()
        };
        let status = |settings: &Value| field(settings, "endpoint");
        let settings = configure(endpoint(Some(json!("synthetic-endpoint-token")))).await?;
        assert_eq!(
            status(&settings),
            json!({"protocol":"openai_compatible","base_url":"http://127.0.0.1:11434/v1",
                "models":["model-a"],"has_api_key":true})
        );
        assert_eq!(
            field(&settings, "setup"),
            Value::Null,
            "no opencode login is offered"
        );
        assert!(!settings.to_string().contains("synthetic-endpoint-token"));
        let saved = Config::load(&dir)?;
        assert_eq!(
            saved.provider_env.get(Provider::Opencode)[providers::OPENCODE_ENDPOINT_KEY],
            "synthetic-endpoint-token"
        );
        assert!(!serde_json::to_string(&saved.providers)?.contains("synthetic-endpoint-token"));
        assert_eq!(
            status(&configure(endpoint(None)).await?)["has_api_key"],
            true
        );
        let removed_key = endpoint(Some(Value::Null));
        assert_eq!(status(&configure(removed_key).await?)["has_api_key"], false);
        configure(endpoint(Some(json!("synthetic-endpoint-token")))).await?;
        let removed = configure(Value::Null).await?;
        assert_eq!(status(&removed), Value::Null);
        assert!(
            field(&removed, "setup").is_object(),
            "the login returns with the endpoint gone"
        );
        let local = node.providers();
        assert!(local.switches.opencode_endpoint.is_none());
        assert!(
            !local
                .env
                .get(Provider::Opencode)
                .contains_key(providers::OPENCODE_ENDPOINT_KEY)
        );
        assert!(
            node.configure_provider(
                serde_json::from_value(
                    json!({"provider":"pi","opencode_endpoint":endpoint(None)})
                )?,
                &owner,
                None,
            )
            .await
            .is_err()
        );
        drop(node);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn pi_endpoint_token_is_private_and_write_only() -> Result<()> {
        let (node, admin, dir) = super::super::test_support::node().await?;
        let owner = admin.device_id()?;
        let endpoint = |api_key: Option<Value>| {
            let mut endpoint = json!({"protocol":"openai_compatible",
                "base_url":"http://127.0.0.1:11434/v1","models":["model-a"]});
            if let Some(api_key) = api_key {
                endpoint["api_key"] = api_key;
            }
            endpoint
        };
        let settings = node.configure_provider(
            serde_json::from_value(json!({"provider":"pi","pi_endpoint":endpoint(Some(json!("synthetic-pi-token")))}))?,
            &owner,
            None,
        ).await?;
        let status = settings["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["provider"] == "pi")
            .unwrap();
        assert_eq!(status["endpoint"]["has_api_key"], true);
        assert!(!settings.to_string().contains("synthetic-pi-token"));
        let saved = Config::load(&dir)?;
        assert_eq!(
            saved.provider_env.get(Provider::Pi)[providers::PI_ENDPOINT_KEY],
            "synthetic-pi-token"
        );
        assert!(!serde_json::to_string(&saved.providers)?.contains("synthetic-pi-token"));
        let removed = node.configure_provider(
            serde_json::from_value(json!({"provider":"pi","pi_endpoint":{"protocol":"openai_compatible","base_url":"http://127.0.0.1:11434/v1","models":["model-a"],"api_key":null}}))?,
            &owner,
            None,
        ).await?;
        let status = removed["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["provider"] == "pi")
            .unwrap();
        assert_eq!(status["endpoint"]["has_api_key"], false);
        drop(node);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn pi_endpoint_changes_keep_the_manager_model_in_sync() -> Result<()> {
        let (node, admin, dir) = super::super::test_support::node().await?;
        let owner = admin.device_id()?;
        let endpoint = |models: &[&str]| {
            json!({
                "protocol":"openai_compatible",
                "base_url":"http://127.0.0.1:11434/v1",
                "models":models,
            })
        };
        node.configure_provider(
            serde_json::from_value(json!({"provider":"pi","pi_endpoint":endpoint(&["model-a"])}))?,
            &owner,
            None,
        )
        .await?;
        node.configure_provider(
            serde_json::from_value(json!({"provider":"pi","bot":true}))?,
            &owner,
            None,
        )
        .await?;
        assert_eq!(
            node.manager().expect("Pi manager").model,
            "vibeface/model-a"
        );

        node.configure_provider(
            serde_json::from_value(json!({"provider":"pi","pi_endpoint":endpoint(&["model-b"])}))?,
            &owner,
            None,
        )
        .await?;
        assert_eq!(
            node.manager().expect("Pi manager").model,
            "vibeface/model-b"
        );

        node.configure_provider(
            serde_json::from_value(json!({"provider":"pi","pi_endpoint":null}))?,
            &owner,
            None,
        )
        .await?;
        assert_eq!(node.manager().expect("Pi manager").model, "");
        drop(node);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn unavailable_directories_can_be_preserved_repaired_and_reattached() -> Result<()> {
        let (node, admin, dir) = super::super::test_support::node().await?;
        let owner = admin.device_id()?;
        let root = dir.join("root");
        crate::config::private_dir(&root)?;
        let root = root.canonicalize()?;
        std::fs::write(root.join("sentinel"), "user-data")?;
        node.configure_provider(
            serde_json::from_value(
                json!({"provider":"cursor","bot":true,"bin":"/fixture/missing-cursor"}),
            )?,
            &owner,
            None,
        )
        .await?;
        let mut settings = node.settings_snapshot();
        settings.roots = vec![root.clone()];
        node.configure_node(settings.clone(), &owner, None).await?;
        let workspace = settings
            .manager
            .as_ref()
            .context("manager")?
            .workspace
            .clone();
        std::fs::write(workspace.join("sentinel"), "workspace-data")?;
        let detached_root = dir.join("detached-root");
        let detached_workspace = dir.join("detached-workspace");
        std::fs::rename(&root, &detached_root)?;
        std::fs::rename(&workspace, &detached_workspace)?;
        assert!(node.allowed_path(root.to_str().context("root")?).is_err());
        assert!(
            node.allowed_path(detached_root.to_str().context("detached root")?)
                .is_err()
        );
        assert!(
            node.manager_config(
                settings.manager.clone().context("manager")?,
                &node.providers()
            )
            .is_err()
        );
        assert_eq!(node.manager_state().await, Some(json!("needs_setup")));
        let status = node.node_settings().await?;
        assert_eq!(status["settings"], serde_json::to_value(&settings)?);
        assert!(
            status["providers"][1]["issues"]
                .as_array()
                .context("issues")?
                .iter()
                .any(|issue| issue["code"] == "workspace_missing")
        );
        node.configure_node(settings.clone(), &owner, None).await?;
        {
            let _save = node.config_save.lock().await;
            node.write_providers(
                |target| {
                    target.local.env.apply(
                        Provider::Cursor,
                        [("FIXTURE_SETTING".into(), Some("fixture-value".into()))].into(),
                    )
                },
                None,
            )
            .await?;
        }
        assert!(!root.exists() && !workspace.exists());
        drop(node);
        let node = Runtime::open(&dir).await?;
        assert_eq!(
            serde_json::to_value(node.settings_snapshot())?,
            serde_json::to_value(&settings)?
        );
        assert!(!root.exists() && !workspace.exists());
        let mut invalid = settings.clone();
        invalid.roots.push(dir.join("new-missing-root"));
        assert!(node.configure_node(invalid, &owner, None).await.is_err());
        let mut invalid = settings.clone();
        invalid.manager.as_mut().context("manager")?.workspace = dir.join("new-missing-workspace");
        assert!(node.configure_node(invalid, &owner, None).await.is_err());
        let mut removed = settings.clone();
        removed.roots.clear();
        node.configure_node(removed, &owner, None).await?;
        std::fs::rename(&detached_root, &root)?;
        std::fs::rename(&detached_workspace, &workspace)?;
        node.configure_node(settings, &owner, None).await?;
        assert_eq!(node.allowed_path(root.to_str().context("root")?)?, root);
        assert_eq!(std::fs::read_to_string(root.join("sentinel"))?, "user-data");
        assert_eq!(
            std::fs::read_to_string(workspace.join("sentinel"))?,
            "workspace-data"
        );
        assert!(
            node.manager_config(node.manager().context("manager")?, &node.providers())
                .is_ok()
        );
        drop(node);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn codex_setup_uses_selected_node_without_exposing_provider_keys() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("vibeface-codex-setup-{}", uuid::Uuid::new_v4()));
        let bin = dir.join("nvm/bin");
        std::fs::create_dir_all(&bin)?;
        std::fs::write(bin.join("codex"), "#!/usr/bin/env node\n")?;
        std::fs::write(
            bin.join("node"),
            "#!/bin/sh\nprintf '%s|%s|%s\\n' \"$2\" \"$CODEX_HOME\" \"${FIXTURE_API_KEY-unset}\"\n",
        )?;
        for name in ["codex", "node"] {
            std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o700))?;
        }
        let mut local = providers::Local {
            switches: Default::default(),
            bins: [(Provider::Codex, bin.join("codex"))].into_iter().collect(),
            env: Default::default(),
        };
        local.env.apply(
            Provider::Codex,
            BTreeMap::from([
                (
                    "PATH".into(),
                    Some(dir.join("empty").to_string_lossy().into_owned()),
                ),
                (
                    "FIXTURE_API_KEY".into(),
                    Some("synthetic-secret-value".into()),
                ),
            ]),
        )?;
        let roots = ProviderRoots::new(&dir.join("node"));
        let setup = provider_setup(Provider::Codex, &local, &roots).context("Codex setup")?;
        let command = setup["command"].as_str().context("setup command")?;
        assert!(
            !command.contains("FIXTURE_API_KEY") && !command.contains("synthetic-secret-value")
        );
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", command])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!("login|{}|unset\n", roots.codex_home.display())
        );
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn private_setup_commands_run_with_the_same_roots_and_preserve_auth_environment() -> Result<()>
    {
        let dir = std::env::temp_dir().join(format!("vibeface-setup-'{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let bin = dir.join("fake provider");
        std::fs::write(
            &bin,
            r#"#!/usr/bin/env python3
import json, os, pathlib, sys
names = ['CODEX_HOME', 'CLAUDE_CONFIG_DIR', 'XDG_DATA_HOME', 'XDG_CONFIG_HOME', 'XDG_STATE_HOME', 'XDG_CACHE_HOME', 'OPENCODE_DB', 'OPENCODE_CONFIG_DIR', 'OPENCODE_CONFIG', 'OPENCODE_CONFIG_CONTENT', 'OPENCODE_CLI_CONFIG_CONTENT', 'OPENCODE_TEST_HOME', 'OPENCODE_DISABLE_PROJECT_CONFIG', 'OPENCODE_CONFIG_PROJECT_DISABLE', 'OPENCODE_DISABLE_CLAUDE_CODE', 'CURSOR_API_KEY', 'CURSOR_AUTH_TOKEN', 'AGENT_CLI_CREDENTIAL_STORE']
pathlib.Path(__file__).with_name('observed.json').write_text(json.dumps({'args': sys.argv[1:], 'env': {name: os.environ.get(name) for name in names}, 'auth': os.environ.get('FAKE_LOGIN_AUTH')}))
"#,
        )?;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700))?;
        let local = providers::Local {
            switches: providers::Providers::default(),
            bins: Provider::ALL
                .into_iter()
                .map(|provider| (provider, bin.clone()))
                .collect(),
            env: providers::ProviderEnv::default(),
        };
        let roots = ProviderRoots::new(&dir);
        for (provider, args) in [
            (Provider::Codex, vec!["login"]),
            (Provider::Claude, vec!["auth", "login"]),
            (Provider::Cursor, vec!["login"]),
            (Provider::Opencode, vec!["--standalone", "auth", "login"]),
        ] {
            let setup = provider_setup(provider, &local, &roots).context("private setup")?;
            let mut command = std::process::Command::new("/bin/sh");
            command.args(["-c", setup["command"].as_str().context("command")?]);
            command.env("FAKE_LOGIN_AUTH", "fixture-auth");
            for name in [
                "CODEX_HOME",
                "CLAUDE_CONFIG_DIR",
                "OPENCODE_DB",
                "OPENCODE_CONFIG",
                "OPENCODE_CONFIG_CONTENT",
                "OPENCODE_CLI_CONFIG_CONTENT",
                "OPENCODE_CONFIG_DIR",
                "OPENCODE_TEST_HOME",
                "XDG_DATA_HOME",
                "XDG_CONFIG_HOME",
                "XDG_STATE_HOME",
                "XDG_CACHE_HOME",
                "CURSOR_API_KEY",
                "CURSOR_AUTH_TOKEN",
                "AGENT_CLI_CREDENTIAL_STORE",
            ] {
                command.env(name, "/external/user");
            }
            assert!(command.status()?.success());
            let observed: Value =
                serde_json::from_slice(&std::fs::read(dir.join("observed.json"))?)?;
            assert_eq!(observed["args"], json!(args));
            assert_eq!(observed["auth"], "fixture-auth");
            if provider == Provider::Cursor {
                for name in vibeface_bridge::agent::CURSOR_AUTH_OVERRIDES {
                    assert_eq!(observed["env"][name], Value::Null);
                }
                let mut unsupported = local.clone();
                unsupported
                    .bins
                    .insert(Provider::Cursor, dir.join("cursor-sdk-bridge"));
                let setup = provider_setup(Provider::Cursor, &unsupported, &roots)
                    .context("official setup")?;
                assert!(
                    !setup["command"]
                        .as_str()
                        .unwrap()
                        .contains("cursor-sdk-bridge")
                );
            }
            for (name, value) in roots.env(provider) {
                assert_eq!(observed["env"][&name], value, "{name}");
            }
            if provider == Provider::Opencode {
                for name in [
                    "OPENCODE_CONFIG",
                    "OPENCODE_CONFIG_CONTENT",
                    "OPENCODE_CLI_CONFIG_CONTENT",
                    "OPENCODE_TEST_HOME",
                ] {
                    assert_eq!(observed["env"][name], Value::Null);
                }
            }
        }
        let mut system = local;
        system.switches.codex_app_server.mode = AppServerMode::System;
        assert!(provider_setup(Provider::Codex, &system, &roots).is_none());
        assert!(provider_setup(Provider::Pi, &system, &roots).is_none());
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn clearing_a_cursor_execution_model_removes_the_override() {
        let mut local = providers::Local {
            switches: Default::default(),
            bins: Default::default(),
            env: Default::default(),
        };
        let mut manager = None;
        let mut triage = Default::default();
        for input in ["custom", "  ", "auto", ""] {
            let change: ProviderChange = serde_json::from_value(json!({
                "provider":"cursor", "execution_model":input,
            }))
            .unwrap();
            change
                .apply(
                    Target {
                        local: &mut local,
                        manager: &mut manager,
                        triage: &mut triage,
                    },
                    None,
                )
                .unwrap();
            assert_eq!(
                local
                    .switches
                    .execution_models
                    .get(&Provider::Cursor)
                    .map(String::as_str),
                (!input.trim().is_empty()).then_some(input)
            );
        }
        assert_eq!(Provider::Cursor.model(""), "auto");
    }
}
