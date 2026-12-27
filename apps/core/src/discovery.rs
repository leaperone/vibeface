//! Finds the paths this computer's providers need and writes them into the Node's own
//! configuration once, where Settings shows them and the owner can change them. Nothing is
//! guessed while running: a value is filled only for an enabled use or explicit local connection.
//! The paths stay in the private `config.json` snapshot; they never reach shared records.
use crate::{
    config::{Config, ManagerSettings},
    providers::{AppServerMode, Local, Provider, ProviderEnv},
};
use anyhow::Result;
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    path::{Path, PathBuf},
};

mod environment;

pub(crate) struct LocalConnect {
    pub provider: Provider,
    pub explicit_env_names: BTreeSet<String>,
}

impl LocalConnect {
    fn names(&self, local: &Local, codex_config: Option<&str>) -> Result<Vec<String>> {
        if !local.launches(self.provider) {
            return Ok(vec![]);
        }
        let keys = self.provider.key_variables(local.env.get(self.provider));
        let _ = codex_config;
        Ok(keys
            .map_err(|_| LocalSourceError)?
            .into_iter()
            .filter(|name| {
                !local.env.get(self.provider).contains_key(name)
                    && !self.explicit_env_names.contains(name)
            })
            .collect())
    }
}

#[derive(Debug)]
pub(crate) struct LocalSourceError;

impl std::fmt::Display for LocalSourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "could not read local AI service settings; retry or configure the service manually",
        )
    }
}

impl std::error::Error for LocalSourceError {}

pub(crate) async fn complete_local(
    local: &mut Local,
    connect: &LocalConnect,
    codex_config: Option<&str>,
    host: &Host,
) -> Result<bool> {
    if !local.launches(connect.provider) {
        return Ok(false);
    }
    let mut next = local.clone();
    if connect.provider == Provider::Cursor
        && next
            .bins
            .get(&Provider::Cursor)
            .is_none_or(|bin| vibeface_bridge::agent::is_cursor_sdk_bridge(bin))
    {
        next.bins.remove(&Provider::Cursor);
        let provider_host = Host {
            path: next
                .env
                .get(Provider::Cursor)
                .get("PATH")
                .map(OsString::from)
                .or(host.path.clone()),
            ..host.clone()
        };
        if let Some(bin) = provider_host.program(Provider::Cursor.default_bin()) {
            next.bins.insert(Provider::Cursor, bin);
        }
    }
    let bin = next.bin(connect.provider);
    let selected = bare(&bin)
        .and_then(|name| host.program(name))
        .unwrap_or_else(|| bin.clone());
    let needs_program = !next.bins.contains_key(&connect.provider) && !host.installed(&bin);
    let needs_node = uses_path_node(&selected)
        && !runnable(Path::new("node"), host.path.as_ref())
        && host.program("node").is_none();
    if !local.env.get(connect.provider).contains_key("PATH")
        && !connect.explicit_env_names.contains("PATH")
        && (needs_program || needs_node)
        && let Some(path) = environment::program_path(host).await?
    {
        let discovered = Host {
            path: Some(path.clone()),
            ..host.clone()
        };
        if needs_program && let Some(found) = bare(&bin).and_then(|name| discovered.program(name)) {
            next.bins.insert(connect.provider, found);
        }
        let selected = next
            .bins
            .get(&connect.provider)
            .cloned()
            .unwrap_or(selected);
        if uses_path_node(&selected) && runnable(Path::new("node"), Some(&path)) {
            next.env.apply(
                connect.provider,
                BTreeMap::from([(
                    "PATH".into(),
                    Some(path.into_string().map_err(|_| LocalSourceError)?),
                )]),
            )?;
        }
    }
    let names = connect.names(local, codex_config)?;
    let values = environment::missing(&names, host).await?;
    for value in values.values() {
        crate::logging::add_credential(value);
    }
    next.env
        .apply(
            connect.provider,
            values
                .into_iter()
                .map(|(name, value)| (name, Some(value)))
                .collect(),
        )
        .map_err(|_| LocalSourceError)?;
    let changed = next.bins != local.bins || next.env != local.env;
    *local = next;
    Ok(changed)
}

pub const CODEX_HOME: &str = "CODEX_HOME";

/// Codex is not on this computer: something the owner sets up, not a failure, so the client
/// channel tags it with [`CodexMissing::CODE`].
#[derive(Debug)]
pub struct CodexMissing;
impl CodexMissing {
    pub const CODE: &str = "codex_missing";
}
impl std::fmt::Display for CodexMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "no Codex program found on this computer: install Codex or set its program path",
        )
    }
}
impl std::error::Error for CodexMissing {}

/// What the Node's own environment says about where things are on this computer.
#[derive(Clone, Debug, Default)]
pub struct Host {
    pub codex_home: Option<PathBuf>,
    pub claude_config: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub nvm_dir: Option<PathBuf>,
    pub path: Option<OsString>,
    #[cfg(test)]
    pub inherited_env: BTreeMap<String, String>,
}

impl Host {
    /// The Node process's environment. Unit tests see an empty one, so they never reach the
    /// operator's own Codex.
    pub fn current() -> Self {
        if cfg!(test) {
            return Self::default();
        }
        let dir = |name| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        Self {
            codex_home: dir(CODEX_HOME),
            claude_config: dir("CLAUDE_CONFIG_DIR"),
            home: dir("HOME").or_else(|| dir("USERPROFILE")),
            nvm_dir: dir("NVM_DIR"),
            path: std::env::var_os("PATH"),
            #[cfg(test)]
            inherited_env: BTreeMap::new(),
        }
    }

    /// Whether `program` is on this computer: it runs as configured, or discovery would find it.
    pub fn installed(&self, program: &Path) -> bool {
        runnable(program, self.path.as_ref())
            || bare(program).and_then(|name| self.program(name)).is_some()
    }

    /// A program's absolute path: from the Node's `PATH`, then where installers put programs
    /// that a service's short `PATH` leaves out.
    pub fn program(&self, name: &str) -> Option<PathBuf> {
        let mut dirs: Vec<PathBuf> = self
            .path
            .iter()
            .flat_map(std::env::split_paths)
            .filter(|dir| dir.is_absolute())
            .collect();
        let home = |dir: &str| self.home.as_ref().map(|home| home.join(dir));
        dirs.extend(home(".local/bin"));
        // Where Claude Code's and opencode's own installers put them.
        dirs.extend(match name {
            "claude" => home(".claude/local"),
            "opencode" => home(".opencode/bin"),
            _ => None,
        });
        for directory in [
            ".npm-global/bin",
            ".bun/bin",
            ".volta/bin",
            "AppData/Roaming/npm",
        ] {
            dirs.extend(home(directory));
        }
        if !cfg!(test) {
            dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
        }
        if name == "codex" && !cfg!(test) {
            dirs.push("/Applications/Codex.app/Contents/Resources".into());
        }
        dirs.extend(self.nvm_bins());
        let names: &[&str] = if name == "agent" {
            &["agent", "cursor-agent"]
        } else {
            &[name]
        };
        dirs.into_iter()
            .filter(|dir| dir.is_absolute())
            .flat_map(|dir| {
                names.iter().flat_map(move |name| {
                    vibeface_bridge::platform::program::candidates(&dir.join(name))
                })
            })
            .find(|path| executable_file(path))
    }

    fn nvm_bins(&self) -> Vec<PathBuf> {
        let Some(root) = self
            .nvm_dir
            .clone()
            .or_else(|| self.home.as_ref().map(|home| home.join(".nvm")))
        else {
            return vec![];
        };
        if !root.is_absolute() {
            return vec![];
        }
        let mut versions: Vec<_> = std::fs::read_dir(root.join("versions/node"))
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let name = entry.file_name();
                let version = semver::Version::parse(name.to_str()?.strip_prefix('v')?).ok()?;
                let bin = entry.path().join("bin");
                vibeface_bridge::platform::program::candidates(&bin.join("node"))
                    .iter()
                    .any(|node| executable_file(node))
                    .then_some((version, bin))
            })
            .collect();
        versions.sort_by(|(a, path_a), (b, path_b)| b.cmp(a).then(path_a.cmp(path_b)));
        versions.into_iter().map(|(_, path)| path).collect()
    }

    /// The usual project folders in the home folder that exist, for a first folder to offer.
    pub fn project_folders(&self) -> Vec<PathBuf> {
        let Some(home) = &self.home else {
            return Vec::new();
        };
        let mut found: Vec<PathBuf> = [
            "projects",
            "Developer",
            "code",
            "src",
            "dev",
            "repos",
            "workspace",
            "work",
        ]
        .iter()
        .filter_map(|name| home.join(name).canonicalize().ok())
        .filter(|path| path.is_dir())
        .collect();
        found.dedup();
        found
    }

    /// `path` as the owner reads it in a question: under the home folder as `~/…`, elsewhere
    /// only its last two parts, so the full path stays on this computer.
    pub fn display(&self, path: &Path) -> String {
        self.tilde(path).unwrap_or_else(|| {
            let parts: Vec<_> = path.components().rev().take(2).collect();
            let tail: PathBuf = parts.into_iter().rev().collect();
            format!("…/{}", tail.display())
        })
    }

    /// `path` under the home folder, written from `~`.
    pub fn tilde(&self, path: &Path) -> Option<String> {
        let rest = path.strip_prefix(self.home.as_ref()?).ok()?;
        Some(match rest.as_os_str().is_empty() {
            true => "~".into(),
            false => format!("~/{}", rest.display()),
        })
    }

    /// A path the owner typed, with a leading `~` read as the home folder.
    pub fn expand(&self, path: &Path) -> PathBuf {
        match (path.strip_prefix("~"), &self.home) {
            (Ok(rest), Some(home)) if rest.as_os_str().is_empty() => home.clone(),
            (Ok(rest), Some(home)) => home.join(rest),
            _ => path.to_path_buf(),
        }
    }

    /// Every absolute path string in `value` that lies under the home folder, with how
    /// Settings shows it.
    pub fn display_paths(&self, value: &serde_json::Value) -> BTreeMap<String, String> {
        let mut shown = BTreeMap::new();
        let mut pending = vec![value];
        while let Some(value) = pending.pop() {
            match value {
                serde_json::Value::String(text) if text.starts_with('/') => {
                    if let Some(short) = self.tilde(Path::new(text)) {
                        shown.insert(text.clone(), short);
                    }
                }
                serde_json::Value::Array(items) => pending.extend(items),
                serde_json::Value::Object(fields) => pending.extend(fields.values()),
                _ => {}
            }
        }
        shown
    }
}

pub(crate) fn uses_path_node(path: &Path) -> bool {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut bytes = Vec::new();
    if file.take(256).read_to_end(&mut bytes).is_err() {
        return false;
    }
    let prefix = String::from_utf8_lossy(&bytes);
    let line = prefix.lines().next().unwrap_or_default();
    line.starts_with("#!/usr/bin/env ") && line.split_ascii_whitespace().any(|word| word == "node")
}

pub(crate) fn executable_file(path: &Path) -> bool {
    vibeface_bridge::platform::privatefs::is_executable(path)
}

/// Whether `program` runs as configured: a path that is an executable file, or a bare name
/// found on the Node's `PATH`.
pub fn runnable(program: &Path, path: Option<&OsString>) -> bool {
    use vibeface_bridge::platform::program;
    if program.components().count() != 1 || program.is_absolute() {
        return program::runnable(program);
    }
    path.is_some_and(|paths| {
        std::env::split_paths(paths).any(|dir| {
            program::candidates(&dir.join(program))
                .iter()
                .any(|candidate| program::runnable(candidate))
        })
    })
}

/// Provider paths for this device, each `None` when it stays as it is, and the providers to
/// turn execution on for. Variables with keys never pass through here.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Paths {
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub execution: BTreeSet<Provider>,
    /// The user's own Codex App Server socket; the mode stays as it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_server_socket: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_home: Option<PathBuf>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub bins: BTreeMap<Provider, PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_sessions: Option<PathBuf>,
}

/// The parts of this device's configuration that provider paths live in.
pub struct Target<'a> {
    pub local: &'a mut Local,
    pub manager: &'a mut Option<ManagerSettings>,
}

impl Paths {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Which settings this sets, for logs that must not hold the paths.
    pub fn names(&self) -> Vec<String> {
        [
            ("execution", !self.execution.is_empty()),
            ("app_server_socket", self.app_server_socket.is_some()),
            ("codex_home", self.codex_home.is_some()),
            ("codex_sessions", self.codex_sessions.is_some()),
        ]
        .into_iter()
        .filter(|(_, set)| *set)
        .map(|(name, _)| name.to_owned())
        .chain(
            self.bins
                .keys()
                .map(|provider| format!("{}_bin", provider.name())),
        )
        .collect()
    }

    /// `other`'s values for what this leaves unset.
    pub fn or(self, other: Paths) -> Paths {
        let mut bins = other.bins;
        bins.extend(self.bins);
        let mut execution = other.execution;
        execution.extend(self.execution);
        Paths {
            execution,
            app_server_socket: self.app_server_socket.or(other.app_server_socket),
            codex_home: self.codex_home.or(other.codex_home),
            bins,
            codex_sessions: self.codex_sessions.or(other.codex_sessions),
        }
    }

    /// Only what differs from `target`.
    pub fn changes(self, target: &Target) -> Paths {
        let differs = |value: Option<PathBuf>, current: Option<&PathBuf>| {
            value.filter(|value| Some(value) != current)
        };
        Paths {
            execution: self
                .execution
                .difference(&target.local.switches.execution)
                .copied()
                .collect(),
            app_server_socket: differs(
                self.app_server_socket,
                target.local.switches.codex_app_server.socket.as_ref(),
            ),
            codex_home: self.codex_home.filter(|home| {
                target.local.env.get(Provider::Codex).get(CODEX_HOME)
                    != Some(&home.to_string_lossy().into_owned())
            }),
            bins: self
                .bins
                .into_iter()
                .filter(|(provider, bin)| *bin != target.local.bin(*provider))
                .collect(),
            codex_sessions: None,
        }
    }

    pub fn apply(&self, target: Target) -> Result<()> {
        target
            .local
            .switches
            .execution
            .extend(self.execution.iter().copied());
        if let Some(socket) = &self.app_server_socket {
            target.local.switches.codex_app_server.socket = Some(socket.clone());
        }
        if let Some(home) = &self.codex_home {
            target.local.env.apply(
                Provider::Codex,
                BTreeMap::from([(CODEX_HOME.into(), Some(home.to_string_lossy().into_owned()))]),
            )?;
        }
        target.local.bins.extend(self.bins.clone());
        Ok(())
    }
}

/// What this computer supplies for enabled uses or an explicitly requested service.
/// External session scanning needs an explicit root.
pub fn missing(target: &Target, requested: Option<Provider>, host: &Host) -> Result<Paths> {
    let local = &*target.local;
    let codex = requested == Some(Provider::Codex)
        || local.switches.app_server_used(
            target
                .manager
                .as_ref()
                .is_some_and(|m| m.provider == Provider::Codex),
        );
    let mut paths = Paths::default();
    let server = &local.switches.codex_app_server;
    let spawn = server.mode == AppServerMode::Spawn;
    let bot = target.manager.as_ref().map(|manager| manager.provider);
    for provider in Provider::ALL {
        let launches = match provider == Provider::Codex {
            true => codex && spawn,
            false => {
                requested == Some(provider)
                    || bot == Some(provider)
                    || local.switches.execution.contains(&provider)
            }
        };
        let bin = local.bin(provider);
        let provider_host = Host {
            path: local
                .env
                .get(provider)
                .get("PATH")
                .map(OsString::from)
                .or(host.path.clone()),
            ..host.clone()
        };
        if launches
            && !runnable(&bin, provider_host.path.as_ref())
            && let Some(found) = bare(&bin).and_then(|name| provider_host.program(name))
        {
            paths.bins.insert(provider, found);
        }
    }
    Ok(paths)
}

/// Fills what `config` and `env` miss for the uses they turn on. `init` runs it before the
/// first save, and a Node before it starts with a saved configuration.
pub fn complete(config: &mut Config, env: &mut ProviderEnv, host: &Host) -> Result<Paths> {
    let mut local = Local {
        switches: config.providers.clone(),
        bins: std::mem::take(&mut config.bins),
        env: std::mem::take(env),
    };
    let filled = missing(
        &Target {
            local: &mut local,
            manager: &mut config.manager,
        },
        None,
        host,
    );
    if let Ok(filled) = &filled {
        filled.apply(Target {
            local: &mut local,
            manager: &mut config.manager,
        })?;
    }
    config.providers = local.switches;
    config.bins = local.bins;
    *env = local.env;
    filled
}

/// Before a Node starts: what its saved configuration misses is found and saved. When Codex
/// cannot be found, nothing is written and loading the configuration says why.
pub fn complete_saved(dir: &Path, host: &Host) -> Result<()> {
    let mut config = Config::load(dir)?;
    let mut env = std::mem::take(&mut config.provider_env);
    let filled = match complete(&mut config, &mut env, host) {
        Ok(filled) => filled,
        Err(error) => {
            tracing::warn!(event = "providers.missing", %error, "provider paths are missing and could not be found");
            return Ok(());
        }
    };
    if filled.is_empty() {
        return Ok(());
    }
    config.provider_env = env;
    config.save(dir)?;
    tracing::info!(event = "providers.discovered", filled = ?filled.names(), "filled missing provider paths from this computer");
    Ok(())
}

/// A program given by name only; a path the owner chose is never replaced.
fn bare(program: &Path) -> Option<&str> {
    (program.components().count() == 1 && !program.is_absolute())
        .then(|| program.to_str())
        .flatten()
}
