use super::{
    Runtime,
    provider_adapter::{ScrubbedStderrTail, safe_model_text},
};
use crate::clock::now_ms;
use crate::config::ManagerSettings;
use crate::providers::{
    self, AppServer, AppServerMode, Authentication, CatalogCoverage, EffortOptions, LaunchCheck,
    ModelCatalog, ModelChoice, ProbeCode, ProbeIssue, ProbeStage, Provider, ProviderProbe,
    ProviderProbeReadiness,
};
use serde_json::Value;
use std::{collections::BTreeMap, path::PathBuf, process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::{
    process::{Child, ChildStderr},
    task::JoinHandle,
};
use vibeface_bridge::agent::{CursorAuthentication, CursorCatalog, CursorObservation};
use vibeface_bridge::platform::tree;

const OUTPUT_LIMIT: u64 = 64 * 1024;
const ANTIGRAVITY_OUTPUT_LIMIT: u64 = 1024 * 1024;
const PROBE_LIMIT: Duration = Duration::from_secs(5);
const ANTIGRAVITY_PROBE_LIMIT: Duration = Duration::from_secs(20);
const CLAUDE_AUTH_CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub(super) struct CachedClaudeLogin {
    bin: PathBuf,
    input_env: BTreeMap<String, String>,
    expires_at: std::time::Instant,
}

#[derive(Clone, PartialEq)]
struct ProbeInput {
    bin: PathBuf,
    env: BTreeMap<String, String>,
    authentication: Option<String>,
    server: Option<AppServer>,
    epoch: u64,
    manager: Option<ManagerSettings>,
}

#[derive(serde::Serialize)]
enum LaunchIdentity<'a> {
    Process {
        bin: PathBuf,
        env: &'a BTreeMap<String, String>,
        authentication: Option<String>,
    },
    System {
        socket: Option<&'a std::path::Path>,
    },
}

pub(super) fn generation_for(
    identity: &crate::crypto::LocalIdentity,
    provider: Provider,
    local: &providers::Local,
) -> anyhow::Result<String> {
    let server = &local.switches.codex_app_server;
    let env = local.launch_env(provider);
    let launch = if provider == Provider::Codex && server.mode == AppServerMode::System {
        LaunchIdentity::System {
            socket: server.socket.as_deref(),
        }
    } else {
        LaunchIdentity::Process {
            bin: local.bin(provider),
            env: &env,
            authentication: (provider == Provider::Codex)
                .then(|| local.codex_external_auth().map(|auth| auth.fingerprint()))
                .flatten(),
        }
    };
    identity.provider_fingerprint(&serde_json::to_vec(&(provider, launch))?)
}

pub(super) struct CachedProviderProbe {
    input: ProbeInput,
    probe: ProviderProbe,
}

impl Runtime {
    pub(crate) fn invalidate_claude_auth_cache(&self) {
        self.claude_auth_cache_gen
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        *self
            .claude_auth_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    fn cached_claude_login_hit(
        &self,
        bin: &std::path::Path,
        env: &BTreeMap<String, String>,
    ) -> bool {
        let Some(entry) = self
            .claude_auth_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        else {
            return false;
        };
        entry.bin == bin && entry.input_env == *env && std::time::Instant::now() < entry.expires_at
    }

    pub(crate) async fn prepare_claude_login_cached(
        &self,
        bin: &std::path::Path,
        env: BTreeMap<String, String>,
    ) -> anyhow::Result<BTreeMap<String, String>> {
        if self.cached_claude_login_hit(bin, &env) {
            return Ok(env);
        }
        let _guard = self
            .provider_probe_locks
            .get(&Provider::Claude)
            .ok_or_else(|| anyhow::anyhow!("missing Claude provider probe lock"))?
            .lock()
            .await;
        if self.cached_claude_login_hit(bin, &env) {
            return Ok(env);
        }
        let generation = self
            .claude_auth_cache_gen
            .load(std::sync::atomic::Ordering::Acquire);
        match self.prepare_claude_login(bin, env.clone()).await {
            Ok(prepared_env) => {
                let mut cache = self
                    .claude_auth_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if self
                    .claude_auth_cache_gen
                    .load(std::sync::atomic::Ordering::Acquire)
                    == generation
                {
                    *cache = Some(CachedClaudeLogin {
                        bin: bin.to_path_buf(),
                        input_env: env,
                        expires_at: std::time::Instant::now() + CLAUDE_AUTH_CACHE_TTL,
                    });
                }
                Ok(prepared_env)
            }
            Err(error) => {
                self.invalidate_claude_auth_cache();
                Err(error)
            }
        }
    }

    pub(crate) async fn prepare_claude_login(
        &self,
        bin: &std::path::Path,
        env: BTreeMap<String, String>,
    ) -> anyhow::Result<BTreeMap<String, String>> {
        let input = ProbeInput {
            bin: bin.into(),
            env,
            authentication: None,
            server: None,
            epoch: 0,
            manager: None,
        };
        let observation = claude_authentication(&input, &self.data_dir).await;
        anyhow::ensure!(
            observation != Ok(Some(Authentication::SignInRequired)),
            "Claude Code requires sign-in; run `claude auth login` on this machine"
        );
        Ok(input.env)
    }

    fn probe_input(&self, provider: Provider, local: &providers::Local) -> ProbeInput {
        ProbeInput {
            bin: local.bin(provider),
            env: local.launch_env(provider),
            authentication: (provider == Provider::Codex)
                .then(|| local.codex_external_auth().map(|auth| auth.fingerprint()))
                .flatten(),
            server: (provider == Provider::Codex).then(|| local.switches.codex_app_server.clone()),
            epoch: 0,
            manager: None,
        }
    }

    fn cached_probe(&self, provider: Provider, local: &providers::Local) -> ProviderProbe {
        let input = self.probe_input(provider, local);
        let mut cache = self
            .provider_probes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = cache
            .entry(provider)
            .or_insert_with(|| CachedProviderProbe {
                input: input.clone(),
                probe: unchecked(provider),
            });
        if entry.input != input {
            *entry = CachedProviderProbe {
                input,
                probe: unchecked(provider),
            };
        }
        entry.probe.clone()
    }

    pub(crate) fn provider_generation(
        &self,
        provider: Provider,
        local: &providers::Local,
    ) -> anyhow::Result<String> {
        generation_for(&self.identity, provider, local)
    }

    pub(crate) async fn provider_probe_snapshot(&self, provider: Provider) -> ProviderProbe {
        let local = self.providers();
        let mut probe = self.cached_probe(provider, &local);
        if providers::ProviderRoots::new(&self.data_dir).imported_login_expired(provider, &local) {
            probe.authentication = Authentication::SignInRequired;
        }
        if let Some(issue) = prerequisites(provider, &local) {
            probe.launch = LaunchCheck::Failed { issue };
            return probe;
        }
        probe
    }

    pub(crate) async fn provider_readiness(
        &self,
        provider: Provider,
        model: &str,
    ) -> ProviderProbeReadiness {
        self.provider_probe_snapshot(provider)
            .await
            .readiness(model)
    }

    pub(crate) async fn provider_catalog(&self, provider: Provider) -> ModelCatalog {
        self.provider_probe_snapshot(provider).await.catalog
    }

    pub(crate) async fn probe_provider(&self, provider: Provider) -> ProviderProbe {
        let _refresh = self.provider_probe_locks[&provider].lock().await;
        let local = self.providers();
        let input = self.probe_input(provider, &local);
        let mut probe = self.provider_probe_snapshot(provider).await;
        if provider == Provider::Claude {
            self.invalidate_claude_auth_cache();
        }
        probe.authentication = Authentication::Unverified;
        probe.catalog = ModelCatalog::default();
        if prerequisites(provider, &local).is_none()
            && matches!(probe.launch, LaunchCheck::Failed { .. })
        {
            probe.launch = LaunchCheck::Unchecked;
        }
        if providers::ProviderRoots::new(&self.data_dir).imported_login_expired(provider, &local) {
            probe.authentication = Authentication::SignInRequired;
        } else if provider == Provider::Codex {
            if prerequisites(provider, &local).is_none() {
                probe.launch = LaunchCheck::Launchable;
                let roots = providers::ProviderRoots::new(&self.data_dir);
                let has_key = local
                    .launch_env(Provider::Codex)
                    .keys()
                    .any(|key| key == "OPENAI_API_KEY" || key == "CODEX_API_KEY");
                let has_auth_file = roots.codex_home.join("auth.json").is_file();
                probe.authentication = if has_key || has_auth_file {
                    Authentication::Authenticated
                } else {
                    Authentication::Unverified
                };
            }
        } else if matches!(
            probe.launch,
            LaunchCheck::Unchecked | LaunchCheck::Launchable
        ) {
            probe.launch = LaunchCheck::Unchecked;
            match provider {
                Provider::Claude => match claude_authentication(&input, &self.data_dir).await {
                    Ok(Some(authentication)) => {
                        probe.launch = LaunchCheck::Launchable;
                        probe.authentication = authentication;
                    }
                    Err(issue) => probe.launch = LaunchCheck::Failed { issue },
                    Ok(None) => {}
                },
                Provider::Pi => match pi_catalog(&input, &self.data_dir).await {
                    Ok(Some(catalog)) => {
                        probe.launch = LaunchCheck::Launchable;
                        probe.catalog = catalog;
                    }
                    Err(issue) => probe.launch = LaunchCheck::Failed { issue },
                    Ok(None) => {}
                },
                Provider::Antigravity => match antigravity_probe(&input, &self.data_dir).await {
                    Ok(observation) => {
                        if observation.launchable {
                            probe.launch = LaunchCheck::Launchable;
                        }
                        probe.authentication = observation.authentication;
                        probe.catalog = observation.catalog;
                        if observation.version.is_some() {
                            probe.version = observation.version;
                        }
                    }
                    Err(issue) => probe.launch = LaunchCheck::Failed { issue },
                },
                _ => {}
            }
        }
        probe.checked_at_ms = Some(now_ms());
        if self.probe_input(provider, &self.providers()) == input {
            let mut cache = self
                .provider_probes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = cache.get_mut(&provider)
                && entry.input == input
                && entry.probe.config_id == probe.config_id
            {
                entry.probe = probe.clone();
                return probe;
            }
        }
        self.provider_probe_snapshot(provider).await
    }
}

fn cursor_authentication(observation: &CursorObservation) -> Authentication {
    match observation.authentication {
        CursorAuthentication::Authenticated => Authentication::Authenticated,
        CursorAuthentication::SignInRequired => Authentication::SignInRequired,
        CursorAuthentication::Unknown => Authentication::Unverified,
    }
}

fn cursor_catalog(observation: &CursorObservation) -> ModelCatalog {
    let CursorCatalog::Available { models } = &observation.catalog else {
        return ModelCatalog::default();
    };
    let models = models
        .iter()
        .filter(|model| safe_model_text(&model.id) && safe_model_text(&model.display_name))
        .map(|model| ModelChoice {
            id: model.id.clone(),
            name: model.display_name.clone(),
            default: false,
            effort: EffortOptions::Unknown,
        })
        .collect();
    ModelCatalog::Available {
        models,
        coverage: CatalogCoverage::Partial,
    }
}

/// Names a probe's process tree in this account's job object namespace.
const PROBE_TREE_KEY: &str = "provider-probe";

struct ProbeChild {
    child: Child,
    tree: tree::Tree,
}

fn stderr_task(stderr: Option<ChildStderr>) -> Option<JoinHandle<ScrubbedStderrTail>> {
    stderr.map(|stderr| tokio::spawn(ScrubbedStderrTail::read(stderr)))
}

async fn finish_stderr(task: Option<JoinHandle<ScrubbedStderrTail>>) -> ScrubbedStderrTail {
    let Some(task) = task else {
        return ScrubbedStderrTail::default();
    };
    tokio::time::timeout(Duration::from_millis(250), task)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
}

fn probe_issue(
    stage: ProbeStage,
    code: ProbeCode,
    tail: &ScrubbedStderrTail,
    pending: bool,
) -> ProbeIssue {
    let mut issue = ProbeIssue::new(stage, code);
    issue.safe_error = tail
        .safe_error()
        .or(pending.then_some("provider_disconnected"))
        .map(str::to_owned);
    issue
}

impl Drop for ProbeChild {
    fn drop(&mut self) {
        // A cancelled probe must also stop helpers the CLI started.
        self.tree.kill();
    }
}

fn spawn_probe(
    input: &ProbeInput,
    fallback: &std::path::Path,
    args: &[&str],
) -> Result<ProbeChild, ProbeIssue> {
    let mut command = std::process::Command::new(&input.bin);
    #[cfg(test)]
    for name in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CONFIG_DIR",
    ] {
        command.env_remove(name);
    }
    for (name, _) in std::env::vars_os() {
        let text = name.to_string_lossy();
        if text.starts_with("VIBEFACE_")
            || matches!(text.as_ref(), "CLAUDECODE" | "CLAUDE_CODE_ENTRYPOINT")
        {
            command.env_remove(name);
        }
    }
    command
        .args(args)
        .envs(&input.env)
        .current_dir(
            input
                .manager
                .as_ref()
                .map_or(fallback, |manager| manager.workspace.as_path()),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (tree, child) = tree::Tree::spawn(command, PROBE_TREE_KEY, true).map_err(|error| {
        let missing = error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound);
        if missing {
            ProbeIssue::new(ProbeStage::Install, ProbeCode::NotInstalled)
        } else {
            ProbeIssue::new(ProbeStage::Launch, ProbeCode::LaunchFailed)
        }
    })?;
    Ok(ProbeChild { child, tree })
}

async fn claude_authentication(
    input: &ProbeInput,
    fallback: &std::path::Path,
) -> Result<Option<Authentication>, ProbeIssue> {
    let mut process = spawn_probe(input, fallback, &["auth", "status", "--json"])?;
    process.child.stdin.take();
    let stderr = stderr_task(process.child.stderr.take());
    let Some(stdout) = process.child.stdout.take() else {
        drop(process);
        let _ = finish_stderr(stderr).await;
        return Ok(None);
    };
    let mut stdout = stdout.take(OUTPUT_LIMIT + 1);
    let mut bytes = Vec::new();
    let status = tokio::time::timeout(PROBE_LIMIT, async {
        stdout.read_to_end(&mut bytes).await.ok()?;
        if bytes.len() > OUTPUT_LIMIT as usize {
            return None;
        }
        process.child.wait().await.ok()
    })
    .await
    .ok()
    .flatten();
    let pending = status.is_none() || bytes.is_empty();
    drop(process);
    let tail = finish_stderr(stderr).await;
    if let Some(authentication) = status
        .as_ref()
        .and_then(|status| claude_authentication_response(&bytes, status.success()))
    {
        return Ok(Some(authentication));
    }
    if !tail.is_empty() || pending {
        return Err(probe_issue(
            ProbeStage::Authentication,
            ProbeCode::AuthenticationUnverified,
            &tail,
            pending,
        ));
    }
    Ok(None)
}

fn claude_authentication_response(bytes: &[u8], success: bool) -> Option<Authentication> {
    let status: Value = serde_json::from_slice(bytes).ok()?;
    match status["loggedIn"].as_bool() {
        Some(true) if success => Some(Authentication::Authenticated),
        Some(false) => Some(Authentication::SignInRequired),
        _ => None,
    }
}

async fn pi_catalog(
    input: &ProbeInput,
    fallback: &std::path::Path,
) -> Result<Option<ModelCatalog>, ProbeIssue> {
    let mut process = spawn_probe(
        input,
        fallback,
        &[
            "--mode",
            "rpc",
            "--no-session",
            "--no-tools",
            "--no-extensions",
        ],
    )?;
    let stderr = stderr_task(process.child.stderr.take());
    let (Some(mut stdin), Some(stdout)) = (process.child.stdin.take(), process.child.stdout.take())
    else {
        drop(process);
        let _ = finish_stderr(stderr).await;
        return Ok(None);
    };
    let stdout = stdout.take(OUTPUT_LIMIT + 1);
    let mut stdout = BufReader::new(stdout);
    let mut pending = false;
    let catalog = tokio::time::timeout(PROBE_LIMIT, async {
        stdin
            .write_all(b"{\"id\":\"provider-probe\",\"type\":\"get_available_models\"}\n")
            .await
            .ok()?;
        stdin.flush().await.ok()?;
        pending = true;
        let mut total = 0;
        loop {
            let mut line = String::new();
            let read = stdout.read_line(&mut line).await.ok()?;
            total += read;
            if read == 0 || total > OUTPUT_LIMIT as usize {
                return None;
            }
            let Ok(response) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if response["type"] == "response" && response["id"] == "provider-probe" {
                if response["success"] != true {
                    return None;
                }
                return pi_model_catalog(&response["data"]);
            }
        }
    })
    .await
    .ok()
    .flatten();
    // Reap an exited child before cleanup without treating its exit as an RPC result.
    let _ = process.child.try_wait();
    drop(process);
    let tail = finish_stderr(stderr).await;
    if catalog.is_some() {
        return Ok(catalog);
    }
    if !tail.is_empty() || pending {
        return Err(probe_issue(
            ProbeStage::ModelList,
            ProbeCode::CatalogUnavailable,
            &tail,
            pending,
        ));
    }
    Ok(None)
}

fn pi_model_catalog(data: &Value) -> Option<ModelCatalog> {
    let models = data["models"]
        .as_array()?
        .iter()
        .filter_map(|model| {
            let provider = model["provider"]
                .as_str()
                .filter(|value| safe_model_text(value))?;
            let id = model["id"]
                .as_str()
                .filter(|value| safe_model_text(value))?;
            let id = format!("{provider}/{id}");
            if !safe_model_text(&id) {
                return None;
            }
            Some(ModelChoice {
                name: model["name"]
                    .as_str()
                    .filter(|value| safe_model_text(value))
                    .unwrap_or(&id)
                    .into(),
                id,
                default: false,
                effort: if model["reasoning"] == false {
                    EffortOptions::ProviderControlled
                } else {
                    EffortOptions::Unknown
                },
            })
        })
        .collect();
    Some(ModelCatalog::Available {
        models,
        coverage: CatalogCoverage::Complete,
    })
}

struct AntigravityObservation {
    launchable: bool,
    authentication: Authentication,
    catalog: ModelCatalog,
    version: Option<String>,
}

async fn antigravity_probe(
    input: &ProbeInput,
    fallback: &std::path::Path,
) -> Result<AntigravityObservation, ProbeIssue> {
    let mut agy_input = input.clone();
    agy_input
        .env
        .entry("AGY_CLI_DISABLE_AUTO_UPDATE".into())
        .or_insert_with(|| "true".into());
    let cwd = agy_input
        .manager
        .as_ref()
        .map_or(fallback, |manager| manager.workspace.as_path())
        .to_string_lossy()
        .into_owned();
    let mut process = spawn_probe(
        &agy_input,
        fallback,
        &["acp", "--dangerously-skip-permissions"],
    )?;
    let stderr = stderr_task(process.child.stderr.take());
    let (Some(mut stdin), Some(stdout)) = (process.child.stdin.take(), process.child.stdout.take())
    else {
        drop(process);
        let _ = finish_stderr(stderr).await;
        return Err(ProbeIssue::new(ProbeStage::Launch, ProbeCode::LaunchFailed));
    };
    let stdout = stdout.take(ANTIGRAVITY_OUTPUT_LIMIT + 1);
    let mut stdout = BufReader::new(stdout);
    let mut pending = false;
    let init_req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {
                "fs": { "readTextFile": false, "writeTextFile": false },
                "terminal": false
            },
            "clientInfo": { "name": "zed", "version": "0.0.0" }
        }
    });
    let list_req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "session/list",
        "params": { "cwd": cwd }
    });
    let mut total = 0usize;
    let read_response =
        async |stdout: &mut BufReader<tokio::io::Take<tokio::process::ChildStdout>>,
               total: &mut usize,
               want_id: u64|
               -> Option<Value> {
            loop {
                let mut line = String::new();
                let read = stdout.read_line(&mut line).await.ok()?;
                *total += read;
                if read == 0 || *total > ANTIGRAVITY_OUTPUT_LIMIT as usize {
                    return None;
                }
                let trimmed = line.trim();
                if !trimmed.starts_with('{') {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if msg.get("method").is_none() && msg["id"].as_u64() == Some(want_id) {
                    return Some(msg);
                }
            }
        };
    let rpc_result = tokio::time::timeout(ANTIGRAVITY_PROBE_LIMIT, async {
        let mut init_bytes = serde_json::to_vec(&init_req).ok()?;
        init_bytes.push(b'\n');
        stdin.write_all(&init_bytes).await.ok()?;
        stdin.flush().await.ok()?;
        pending = true;
        let init_resp = read_response(&mut stdout, &mut total, 1).await?;
        if init_resp.get("error").is_some_and(|v| !v.is_null()) {
            return None;
        }
        let version = init_resp["result"]["agentInfo"]["version"]
            .as_str()
            .filter(|v| safe_model_text(v))
            .map(str::to_owned);
        let mut list_bytes = serde_json::to_vec(&list_req).ok()?;
        list_bytes.push(b'\n');
        stdin.write_all(&list_bytes).await.ok()?;
        stdin.flush().await.ok()?;
        let list_resp = read_response(&mut stdout, &mut total, 2).await;
        let authentication = match list_resp {
            Some(resp) if resp.get("error").is_none_or(Value::is_null) => {
                Authentication::Authenticated
            }
            Some(resp) => {
                let code = resp["error"]["code"].as_i64();
                let message = resp["error"]["message"]
                    .as_str()
                    .unwrap_or_default()
                    .to_lowercase();
                if code == Some(-32000)
                    || message.contains("unauthenticated")
                    || message.contains("not logged in")
                    || message.contains("login")
                    || message.contains("sign in")
                    || message.contains("api key")
                {
                    Authentication::SignInRequired
                } else {
                    Authentication::Unverified
                }
            }
            None => Authentication::Unverified,
        };
        Some((authentication, version))
    })
    .await
    .ok()
    .flatten();
    drop(stdin);
    let _ = process.child.try_wait();
    drop(process);
    let tail = finish_stderr(stderr).await;
    let Some((authentication, version)) = rpc_result else {
        return Err(probe_issue(
            ProbeStage::Launch,
            ProbeCode::LaunchFailed,
            &tail,
            pending,
        ));
    };
    let catalog = antigravity_catalog(&agy_input, fallback)
        .await
        .unwrap_or_default();
    Ok(AntigravityObservation {
        launchable: true,
        authentication,
        catalog,
        version,
    })
}

async fn antigravity_catalog(
    input: &ProbeInput,
    fallback: &std::path::Path,
) -> Option<ModelCatalog> {
    let mut process = spawn_probe(input, fallback, &["models"]).ok()?;
    process.child.stdin.take();
    let stderr = stderr_task(process.child.stderr.take());
    let Some(stdout) = process.child.stdout.take() else {
        drop(process);
        let _ = finish_stderr(stderr).await;
        return None;
    };
    let mut stdout = stdout.take(ANTIGRAVITY_OUTPUT_LIMIT + 1);
    let mut bytes = Vec::new();
    let status = tokio::time::timeout(ANTIGRAVITY_PROBE_LIMIT, async {
        stdout.read_to_end(&mut bytes).await.ok()?;
        if bytes.len() > ANTIGRAVITY_OUTPUT_LIMIT as usize {
            return None;
        }
        process.child.wait().await.ok()
    })
    .await
    .ok()
    .flatten();
    drop(process);
    let _ = finish_stderr(stderr).await;
    if !status.is_some_and(|status| status.success()) {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    let models: Vec<ModelChoice> = parse_antigravity_models_output(&text)
        .into_iter()
        .filter(|(id, name)| safe_model_text(id) && safe_model_text(name))
        .map(|(id, name)| ModelChoice {
            id,
            name,
            default: false,
            effort: EffortOptions::Unknown,
        })
        .collect();
    if models.is_empty() {
        return None;
    }
    Some(ModelCatalog::Available {
        models,
        coverage: CatalogCoverage::Complete,
    })
}

fn unchecked(provider: Provider) -> ProviderProbe {
    ProviderProbe {
        provider,
        config_id: uuid::Uuid::new_v4().simple().to_string(),
        checked_at_ms: None,
        launch: LaunchCheck::Unchecked,
        authentication: Authentication::Unverified,
        catalog: ModelCatalog::default(),
        version: None,
    }
}

fn prerequisites(provider: Provider, local: &providers::Local) -> Option<ProbeIssue> {
    if !local.launches(provider) {
        return None;
    }
    let bin = local.bin(provider);
    let env = local.launch_env(provider);
    let path = env
        .get("PATH")
        .map(std::ffi::OsString::from)
        .or_else(|| crate::discovery::Host::current().path);
    if !crate::discovery::runnable(&bin, path.as_ref()) {
        return Some(ProbeIssue::new(
            ProbeStage::Install,
            ProbeCode::NotInstalled,
        ));
    }
    let Ok(required) = provider.key_variables(&env) else {
        return Some(ProbeIssue::new(
            ProbeStage::Launch,
            ProbeCode::ConfigInvalid,
        ));
    };
    if required.iter().any(|name| {
        !env.contains_key(name) && std::env::var_os(name).is_none_or(|value| value.is_empty())
    }) {
        return Some(ProbeIssue::new(
            ProbeStage::Authentication,
            ProbeCode::MissingCredential,
        ));
    }
    None
}

fn parse_antigravity_models_output(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty() && !line.starts_with("Available") && !line.starts_with("---")
        })
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let id = parts.next()?.trim().to_owned();
            if id.is_empty() {
                return None;
            }
            let rest = line[id.len()..].trim();
            let label = if rest.is_empty() {
                id.clone()
            } else {
                rest.to_owned()
            };
            Some((id, label))
        })
        .collect()
}
