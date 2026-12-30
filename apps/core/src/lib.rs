//! Personal Node coordination, linear signed ticket log, remote node control and local runners.
use anyhow::Context as _;
pub mod api;
pub mod client;
pub mod clock;
mod command;
pub mod config;
mod config_edit;
pub mod control;
pub mod control_discovery;
pub mod crypto;
pub mod delivery;
#[allow(dead_code)]
pub mod discovery;
pub mod fetch;
pub mod identity;
pub mod local_access;
pub mod logging;
pub mod maintenance;
pub mod memory_guard;
pub mod model;
pub mod net;
pub mod power;
pub mod providers;
pub mod runtime;
pub mod store;

/// The CLI binary lives beside the core binary in packaged installs.
pub fn sibling_cli() -> anyhow::Result<std::path::PathBuf> {
    let current = std::env::current_exe().context("resolve the Core executable")?;
    let parent = current
        .parent()
        .context("Core executable has no parent directory")?;
    Ok(parent.join(if cfg!(windows) {
        "vibeface.exe"
    } else {
        "vibeface"
    }))
}
