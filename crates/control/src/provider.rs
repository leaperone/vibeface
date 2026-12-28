//! Shared provider identity and local configuration rules for the CLI and Core.
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};
use vibeface_bridge::platform::program;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    #[default]
    Codex,
    Cursor,
    Claude,
    Pi,
    Opencode,
    Antigravity,
}

impl Provider {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Cursor => "cursor",
            Self::Claude => "claude",
            Self::Pi => "pi",
            Self::Opencode => "opencode",
            Self::Antigravity => "antigravity",
        }
    }

    /// Map the provider's default model to the value Core stores in the Node configuration.
    pub fn configured_model(self, model: &str) -> &str {
        match self {
            Self::Cursor if model.trim().is_empty() => "auto",
            Self::Codex | Self::Claude | Self::Pi | Self::Antigravity if model == "auto" => "",
            _ => model,
        }
    }
}

/// An exact command on PATH takes precedence over aliases in any earlier directory.
pub fn command_on_path(name: &Path, path: Option<&OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path?)
        .flat_map(|dir| program::candidates(&dir.join(name)))
        .find(|candidate| program::runnable(candidate))
}

/// Resolve a local Agent command using the same search order on first setup and replay.
/// The caller supplies the host paths so isolated tests never inspect user installations.
pub fn find_program(
    name: &str,
    path: Option<&OsStr>,
    home_dir: Option<&Path>,
    nvm_dir: Option<&Path>,
    include_system: bool,
) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = path
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| dir.is_absolute())
        .collect();
    let home = |dir: &str| home_dir.map(|home| home.join(dir));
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
    if include_system {
        dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    }
    if name == "codex" && include_system {
        dirs.push("/Applications/Codex.app/Contents/Resources".into());
    }
    dirs.extend(nvm_bins(nvm_dir, home_dir));
    let names: &[&str] = if name == "agent" {
        &["agent", "cursor-agent"]
    } else {
        &[name]
    };
    dirs.into_iter()
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| {
            names
                .iter()
                .flat_map(move |name| program::candidates(&dir.join(name)))
        })
        .find(|path| program::runnable(path))
}

fn nvm_bins(nvm_dir: Option<&Path>, home_dir: Option<&Path>) -> Vec<PathBuf> {
    let Some(root) = nvm_dir
        .map(Path::to_owned)
        .or_else(|| home_dir.map(|home| home.join(".nvm")))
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
            program::candidates(&bin.join("node"))
                .iter()
                .any(|node| program::runnable(node))
                .then_some((version, bin))
        })
        .collect();
    versions.sort_by(|(a, path_a), (b, path_b)| b.cmp(a).then(path_a.cmp(path_b)));
    versions.into_iter().map(|(_, path)| path).collect()
}
