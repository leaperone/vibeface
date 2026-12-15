use vibeface_control::inspection::{Inspection, NodeIdentity, NodeStatus};
#[cfg(target_os = "macos")]
pub(crate) mod macos;
pub mod release;
mod service;

#[cfg(test)]
use service::service_data_matches;
use service::{Service, ServiceControl};
#[cfg(windows)]
pub(crate) use service::{TASK, schtasks};
#[cfg(any(windows, test))]
use service::{task_command_line, task_data_matches};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};
use release::{Channel, PROGRAMS, SERVICE_SCRIPT};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    future::Future,
    net::{Ipv4Addr, Ipv6Addr},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::process::Command;
use vibeface_bridge::platform::privatefs;
use vibeface_control::{self, maintenance};

#[derive(Args)]
pub struct Update {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Select the release channel for a managed installation.
    Configure {
        /// Release channel to follow.
        #[arg(long, value_enum)]
        channel: Channel,
        #[arg(long, hide = true, default_value_t = true, action = clap::ArgAction::Set)]
        automatic: bool,
        /// Root of the managed Vibeface installation.
        #[arg(long)]
        install_root: PathBuf,
        #[command(flatten)]
        data: Data,
    },
    /// Show the saved policy, native schedule, and any interrupted activation.
    Status(Data),
    /// Check the selected channel without stopping the node.
    Check(Data),
    /// Install a newer compatible release when this node is idle.
    Apply {
        /// Run as a scheduled user-service update.
        #[arg(long, hide = true)]
        automatic: bool,
        /// Skip backups, bypass idle admission, and reset local state data while preserving identity and configuration.
        #[arg(long, conflicts_with = "automatic")]
        force: bool,
        #[command(flatten)]
        data: Data,
    },
}

#[derive(Args)]
struct Data {
    /// Node data directory.
    #[arg(long, env = "VIBEFACE_DATA_DIR", value_parser = absolute_path, default_value_os_t = crate::default_data_dir())]
    data_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    channel: Channel,
    automatic: bool,
    install_root: PathBuf,
}

#[derive(Debug)]
struct Manifest {
    core_version: semver::Version,
    version: semver::Version,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Prepared,
    Confirmed,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    phase: Phase,
    previous: PathBuf,
    candidate: PathBuf,
    device_id: String,
    backup: Option<PathBuf>,
    /// Whether reconciliation may start the service. A stopped update never does.
    resume_service: bool,
    /// Forced activation skips backups and resets local state data while preserving identity and config.
    force: bool,
    /// Whether `reset_state_data` has actually been started/applied for this journal.
    state_reset: bool,
}

const PRESERVED_DATA_ENTRIES: &[&str] = &[
    "identity.json",
    "config.json",
    "tls-cert.pem",
    "tls-key.pem",
    "update.json",
    "update.lock",
    "update-pending.json",
    "node.lock",
    "delivery-settings.json",
    "delivery-wallet.json",
    "triage-webhook.key",
    "decision-tokens.json",
    "providers",
    "codex-app-server.pid",
    "cursor-agent.pid",
    "service.stdout.log",
    "service.stderr.log",
    "update.stdout.log",
    "update.stderr.log",
];

const BACKUP_RETENTION: usize = 2;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CommittedBackup {
    data_dir: PathBuf,
    device_id: String,
    sequence: u64,
}

#[derive(Debug, Deserialize)]
struct MaintenanceHealth {
    device_id: String,
    version: String,
}

fn absolute_path(value: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err("path must be absolute".into())
    }
}

fn core_binary() -> Result<PathBuf> {
    package_core(
        std::env::current_exe()?
            .parent()
            .context("CLI executable has no parent")?,
    )
}

fn package_core(package: &Path) -> Result<PathBuf> {
    let core = package.join(PROGRAMS[1]);
    #[cfg(target_os = "macos")]
    let core = macos::service_core(&core)?;
    Ok(core)
}

async fn inspect(data: &Path, core: &Path) -> Result<Inspection> {
    vibeface_control::inspection::inspect(core, data).await
}

fn private_dir(path: &Path) -> Result<()> {
    privatefs::create_dir(path)
}

fn private_write(path: &Path, bytes: &[u8]) -> Result<()> {
    private_dir(path.parent().context("private file has no parent")?)?;
    privatefs::write_atomic(path, bytes)
}

pub(crate) fn lock_data_dir(data: &Path) -> Result<File> {
    let file = privatefs::open_or_create(&data.join("node.lock"))?;
    file.try_lock()
        .context("stop the Node using this data directory before updating")?;
    Ok(file)
}

fn policy(data: &Path) -> Result<Policy> {
    saved_policy(data)?.context("configure updates or install the managed Node service first")
}

/// Use the saved installation binding, or discover a current GitHub package for a new service.
pub(crate) fn service_install_root(data: &Path, executable: &Path) -> Result<PathBuf> {
    let executable = fs::canonicalize(executable)?;
    let saved = saved_policy(data)?;
    let root = if let Some(policy) = &saved {
        policy.install_root.clone()
    } else {
        executable
            .parent()
            .and_then(Path::parent)
            .filter(|parent| parent.file_name().is_some_and(|name| name == "releases"))
            .and_then(Path::parent)
            .context("install a published Vibeface package before installing its Node service")?
            .to_path_buf()
    };
    let package = installed(&root)?;
    let binary = root.join("current").join(PROGRAMS[0]);
    ensure!(
        package.join(PROGRAMS[0]) == executable,
        "service management requires the current managed binary; run {}",
        binary.display()
    );
    let root = fs::canonicalize(root)?;
    ensure!(
        !root.starts_with(data),
        "install-root must not be inside the node data directory"
    );
    if saved.is_none() {
        release::verify_sealed_contents(&package, &crate::desktop_node::target()?)
            .context("verify the published managed package")?;
    }
    Ok(root)
}

pub fn npm_install_root(executable: &Path) -> Result<Option<PathBuf>> {
    let executable = fs::canonicalize(executable)?;
    let Some(package) = executable.parent() else {
        return Ok(None);
    };
    let Some(vendor) = package
        .parent()
        .filter(|path| path.file_name().is_some_and(|name| name == "vendor"))
    else {
        return Ok(None);
    };
    let root = vendor.parent().context("npm package root is missing")?;
    #[derive(Deserialize)]
    struct NpmPackage {
        name: String,
        version: semver::Version,
    }
    let npm: NpmPackage = serde_json::from_slice(&fs::read(root.join("package.json"))?)
        .context("invalid npm package metadata")?;
    ensure!(
        npm.name == "@leaperone/vibeface"
            && npm.version == manifest(package)?.version
            && root.join("bin/vibeface.mjs").is_file()
            && executable
                .file_name()
                .is_some_and(|name| name == PROGRAMS[0]),
        "npm package does not match the native Vibeface program"
    );
    Ok(Some(root.to_path_buf()))
}

pub async fn run(options: Update) -> Result<()> {
    ensure!(
        !matches!(
            options.action,
            Action::Configure {
                automatic: false,
                ..
            }
        ),
        "automatic updates are required for managed Node services"
    );
    let data = match &options.action {
        Action::Configure { data, .. }
        | Action::Status(data)
        | Action::Check(data)
        | Action::Apply { data, .. } => &data.data_dir,
    };
    ensure!(data.is_absolute(), "--data-dir must be absolute");
    let data = fs::canonicalize(data).context("initialized data directory is required")?;
    let _lock = update_lock(&data)?;
    if let Some(root) = npm_install_root(&std::env::current_exe()?)? {
        match options.action {
            Action::Status(_) => {
                println!(
                    "{}",
                    serde_json::json!({"distribution":"npm", "install_root":root,
                    "current_version":env!("CARGO_PKG_VERSION"), "automatic":false,
                    "automatic_update_scheduled":false,
                    "recovery_required":data.join("update-pending.json").exists()})
                );
                return Ok(());
            }
            Action::Apply {
                automatic: true, ..
            } => return Ok(()),
            _ => bail!(
                "npm owns this installation; wait for idle, stop any node service, then run npm install -g @leaperone/vibeface@hourly and restart the service"
            ),
        }
    }
    let action = match &options.action {
        Action::Check(_) => Some("check"),
        Action::Apply { .. } => Some("apply"),
        Action::Configure { .. } | Action::Status(_) => None,
    };
    let result = act(options, data.clone()).await;
    if let (Some(action), Err(error)) = (action, &result) {
        let error: String = format!("{error:#}").chars().take(2_000).collect();
        report(
            &data,
            "error",
            "update.failed",
            "update failed",
            serde_json::json!({"action":action,"error":error}),
        )
        .await;
    }
    result
}

/// Puts an update's outcome in `node.log` the way `vibeface log` does, through the running Node,
/// which redacts it. With no Node answering, the outcome stays in the updater's own output.
async fn report(data: &Path, level: &str, event: &str, message: &str, fields: serde_json::Value) {
    let local = crate::LocalNode {
        data_dir: data.to_owned(),
        node_url: None,
    };
    let body = serde_json::json!({"source":"cli","records":[
        {"level":level,"event":event,"message":message,"fields":fields}
    ]});
    let _ = crate::post_local(&local, "/api/log", &body, Duration::from_secs(5)).await;
}

async fn act(options: Update, data: PathBuf) -> Result<()> {
    match options.action {
        Action::Status(_) => {
            let policy = policy(&data)?;
            let current = installed(&policy.install_root)
                .and_then(|path| manifest(&path).map(|m| m.version))
                .ok();
            let scheduled = service_update_schedule(&policy, &data).await.ok().flatten();
            println!(
                "{}",
                serde_json::json!({"policy":policy,"current_version":current,
                    "automatic_update_scheduled":scheduled,
                    "recovery_required":data.join("update-pending.json").exists()})
            );
            Ok(())
        }
        Action::Configure {
            channel,
            install_root,
            ..
        } => {
            ensure!(
                !data.join("update-pending.json").exists(),
                "interrupted update: run update apply with the existing policy first"
            );
            ensure!(
                install_root.is_absolute(),
                "--install-root must be absolute"
            );
            let install_root = fs::canonicalize(install_root)?;
            installed(&install_root)?;
            ensure!(
                !install_root.starts_with(&data),
                "install-root must not be inside the node data directory"
            );
            ensure!(
                saved_policy(&data)?.is_none_or(|existing| existing.install_root == install_root),
                "Node updater is already bound to a different installation"
            );
            let desktop = crate::desktop_node::managed_service_for_data(&data)?;
            let service_id = desktop.as_ref().map(|service| service.service_id.as_str());
            let native = crate::service::native_registration(
                &install_root.join("current"),
                &data,
                service_id,
            )
            .await?;
            let new = Policy {
                channel,
                automatic: true,
                install_root,
            };
            // The update lock prevents the timer from reading the old policy while we configure it.
            if native.installed {
                ensure_timer(&new, &data, service_id, &native).await?;
            }
            persist(&data.join("update.json"), &new)?;
            println!("{}", serde_json::to_string(&new)?);
            Ok(())
        }
        Action::Check(_) => {
            let policy = policy(&data)?;
            let current = manifest(&installed(&policy.install_root)?)?.version;
            let latest = release::check(policy.channel).await?;
            let newer = latest.as_ref().filter(|r| r.version > current);
            report(
                &data,
                "info",
                "update.checked",
                "update checked",
                serde_json::json!({"channel":policy.channel,"current_version":current,
                    "available_version":newer.map(|r|&r.version)}),
            )
            .await;
            println!(
                "{}",
                serde_json::json!({"channel":policy.channel,"current_version":current,
                    "available_version":newer.map(|r|&r.version),
                    "tag":newer.map(|r|&r.tag)})
            );
            Ok(())
        }
        Action::Apply {
            automatic, force, ..
        } => {
            let policy = policy(&data)?;
            let native = managed_registration(&policy, &data).await?;
            if automatic && !native.installed {
                println!("Update deferred until a managed Node service is installed.");
                return Ok(());
            }
            ensure!(
                native.installed,
                "installed managed Node service is required"
            );
            let pending_prepared = if force {
                if let Some(pending) = read_pending_journal(&data.join("update-pending.json"))? {
                    if pending.phase == Phase::Confirmed {
                        recover(&policy, &data).await?;
                        None
                    } else {
                        Some(pending)
                    }
                } else {
                    None
                }
            } else {
                recover(&policy, &data).await?;
                None
            };
            if automatic && !native.running {
                println!(
                    "The scheduled update will check for releases when the managed Node is running again."
                );
                return Ok(());
            }
            let root = fs::canonicalize(&policy.install_root)?;
            ensure!(
                !root.starts_with(&data),
                "install-root must not be inside the node data directory"
            );
            let previous = if let Some(pending) = &pending_prepared {
                validate_journal_package(&pending.previous, &root)?
            } else {
                installed(&policy.install_root)?
            };
            let current = manifest(&previous)?.version;
            let Some(latest) = release::check(policy.channel)
                .await?
                .filter(|r| r.version > current)
            else {
                if pending_prepared.is_some() {
                    recover(&policy, &data).await?;
                }
                report(
                    &data,
                    "info",
                    "update.checked",
                    "update checked",
                    serde_json::json!({"channel":policy.channel,"current_version":current,
                        "available_version":null}),
                )
                .await;
                println!("No newer release is available in the selected channel.");
                return Ok(());
            };
            let candidate = fs::canonicalize(release::stage(&latest, &policy.install_root).await?)?;
            ensure!(
                manifest(&candidate)?.version == latest.version,
                "staged version changed"
            );
            let inspected = inspect(&data, &core_binary()?).await?;
            if let Some(pending) = &pending_prepared {
                ensure!(
                    pending.device_id == inspected.device_id,
                    "update journal belongs to another node"
                );
            }
            prepare_firewall(&inspected, &policy.install_root, &candidate).await?;
            let service = Service::load(&data).await?;
            let (lease, device_id, backup_path) = if force {
                (None, inspected.device_id.clone(), None)
            } else {
                let lease = match maintenance::acquire(&inspected.maintenance_socket).await {
                    Ok(lease) => lease,
                    Err(error) if error.downcast_ref::<maintenance::Busy>().is_some() => {
                        report(
                            &data,
                            "info",
                            "update.deferred",
                            "update deferred until the Node is idle",
                            serde_json::json!({"current_version":current,
                                "available_version":latest.version,"reason":format!("{error:#}")}),
                        )
                        .await;
                        println!("Update deferred; the node could not become idle: {error:#}");
                        return Ok(());
                    }
                    Err(error) => return Err(error.context("request node maintenance")),
                };
                let health = MaintenanceHealth {
                    device_id: lease.health.device_id.clone(),
                    version: lease.health.version.clone(),
                };
                ensure!(
                    health.version == manifest(&previous)?.core_version.to_string(),
                    "running node does not match current package"
                );
                ensure!(
                    health.device_id == inspected.device_id,
                    "running node identity changed"
                );
                let backups = backup_directory(&root)?;
                (
                    Some(lease),
                    health.device_id,
                    Some(backups.join(uuid::Uuid::new_v4().to_string())),
                )
            };
            let mut journal = Journal {
                phase: Phase::Prepared,
                previous,
                candidate,
                device_id,
                backup: backup_path,
                resume_service: true,
                force,
                state_reset: pending_prepared.as_ref().is_some_and(|p| p.state_reset),
            };
            persist(&data.join("update-pending.json"), &journal)?;
            // The open lease closes admission until the service has actually stopped.
            let applied = activate(&policy, &data, &service, &mut journal).await;
            drop(lease);
            if let Err(error) = applied {
                match recover(&policy, &data).await {
                    Ok(()) if installed(&policy.install_root)? == journal.candidate => {
                        maintenance_commit(&data, &journal.candidate)
                            .await
                            .context("confirmed update must reopen admission")?;
                        healthy(&data, &journal.candidate, &journal.device_id).await?;
                    }
                    Ok(()) if journal.state_reset => {
                        bail!(
                            "update failed; previous program restored, local state data was reset (no backup): {error:#}"
                        )
                    }
                    Ok(()) => {
                        bail!("update failed; previous program restored, data was kept: {error:#}")
                    }
                    Err(rollback) => bail!(
                        "update failed: {error:#}; recovery also failed: {rollback:#}; keep update-pending.json and run update apply again"
                    ),
                }
            }
            report(
                &data,
                "info",
                "update.applied",
                "update applied",
                serde_json::json!({"previous_version":current,"version":latest.version,"force":force}),
            )
            .await;
            if let Some(backup_dir) = &journal.backup {
                println!(
                    "Updated to {}. Backup: {}",
                    latest.version,
                    backup_dir.display()
                );
            } else {
                println!(
                    "Force-updated to {} without backup; local state data was reset.",
                    latest.version
                );
            }
            Ok(())
        }
    }
}

async fn maintenance_commit(data: &Path, package: &Path) -> Result<()> {
    let core = package_core(package)?;
    let mut last = None;
    for attempt in 0..15 {
        match inspect(data, &core).await {
            Ok(inspected) => {
                match maintenance::request(
                    &inspected.maintenance_socket,
                    vibeface_control::maintenance::MaintenanceCommand::Commit,
                )
                .await
                {
                    Ok(vibeface_control::maintenance::MaintenanceResponse::Committed(_)) => {
                        return Ok(());
                    }
                    Ok(_) => bail!("node activation was not committed"),
                    Err(error) => last = Some(error),
                }
            }
            Err(error) => last = Some(error),
        }
        if attempt < 14 {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("node activation was not committed")))
}

pub fn update_lock(data: &Path) -> Result<File> {
    let file = privatefs::open_or_create(&data.join("update.lock"))?;
    file.try_lock()
        .context("another updater is already running")?;
    Ok(file)
}

fn manifest(package: &Path) -> Result<Manifest> {
    let metadata = fs::symlink_metadata(package.join("BUILD-INFO.json"))?;
    ensure!(
        metadata.is_file() && metadata.len() <= 64 * 1024,
        "invalid package manifest"
    );
    let build: release::BuildInfo =
        serde_json::from_slice(&fs::read(package.join("BUILD-INFO.json"))?)
            .context("invalid package manifest")?;
    build.validate()?;
    for file in [PROGRAMS[0], PROGRAMS[1], SERVICE_SCRIPT] {
        ensure!(
            fs::symlink_metadata(package.join(file))?
                .file_type()
                .is_file(),
            "package is missing required file {file}"
        );
    }
    for binary in PROGRAMS {
        let path = package.join(binary);
        ensure!(
            privatefs::is_executable(&path),
            "package binary is not a program this account can run: {binary}"
        );
    }
    let web = fs::symlink_metadata(package.join("web"))?;
    ensure!(
        web.is_dir()
            && !web.file_type().is_symlink()
            && fs::read_dir(package.join("web"))?.next().is_some(),
        "package web directory is missing or empty"
    );
    Ok(Manifest {
        core_version: build.core_version.parse()?,
        version: build.version.parse()?,
    })
}

fn installed(root: &Path) -> Result<PathBuf> {
    ensure!(root.is_absolute(), "install-root must be absolute");
    let root = fs::canonicalize(root)?;
    let current = root.join("current");
    ensure!(
        privatefs::is_dir_link(&current)?,
        "managed installation requires a current link"
    );
    let package = fs::canonicalize(current)?;
    ensure!(
        package.starts_with(&root) && package != root,
        "current points outside the installation"
    );
    manifest(&package)?;
    Ok(package)
}

async fn managed_registration(
    policy: &Policy,
    data: &Path,
) -> Result<crate::service::NativeService> {
    let root = fs::canonicalize(&policy.install_root)?;
    ensure!(
        !root.starts_with(data),
        "install-root must not be inside the node data directory"
    );
    installed(&root)?;
    let desktop = crate::desktop_node::managed_service_for_data(data)?;
    crate::service::native_registration(
        &root.join("current"),
        data,
        desktop.as_ref().map(|service| service.service_id.as_str()),
    )
    .await
}

async fn service_update_schedule(policy: &Policy, data: &Path) -> Result<Option<bool>> {
    Ok(managed_registration(policy, data)
        .await?
        .automatic_update_scheduled)
}

fn timer_command(policy: &Policy, data: &Path, service_id: Option<&str>) -> Result<Command> {
    crate::service::native_command(
        &policy.install_root.join("current"),
        data,
        service_id,
        "install-updater",
        true,
    )
}

async fn ensure_timer(
    policy: &Policy,
    data: &Path,
    service_id: Option<&str>,
    native: &crate::service::NativeService,
) -> Result<()> {
    if native.automatic_update_scheduled != Some(true) {
        checked(
            &mut timer_command(policy, data, service_id)?,
            "configure automatic update service",
        )
        .await?;
    }
    Ok(())
}

fn persist(path: &Path, value: &impl Serialize) -> Result<()> {
    private_write(path, &serde_json::to_vec_pretty(value)?)?;
    privatefs::sync_dir(path.parent().context("missing parent directory")?)
}

/// Bind the update policy to this installation, preserving its release channel.
fn bind_install_root(data: &Path, root: &Path) -> Result<Policy> {
    let root = fs::canonicalize(root)?;
    ensure!(
        !root.starts_with(data),
        "install-root must not be inside the node data directory"
    );
    let package = installed(&root)?;
    let policy = match saved_policy(data)? {
        Some(existing) => {
            ensure!(
                existing.install_root == root,
                "node updater is already bound to a different installation"
            );
            if existing.automatic {
                return Ok(existing);
            }
            Policy {
                automatic: true,
                ..existing
            }
        }
        None => {
            let version = manifest(&package)?.version;
            Policy {
                channel: if version.pre.is_empty() {
                    Channel::Stable
                } else {
                    Channel::Hourly
                },
                automatic: true,
                install_root: root,
            }
        }
    };
    persist(&data.join("update.json"), &policy)?;
    Ok(policy)
}

pub(crate) fn bind_desktop_install_root(data: &Path, root: &Path) -> Result<()> {
    bind_install_root(data, root).map(|_| ())
}

pub(crate) async fn ensure_service_updates(
    data: &Path,
    root: &Path,
    service_id: Option<&str>,
    native: &crate::service::NativeService,
) -> Result<()> {
    let policy = bind_install_root(data, root)?;
    ensure_timer(&policy, data, service_id, native).await
}

pub(crate) async fn install_managed_service(
    package: &Path,
    data: &Path,
    service_id: Option<&str>,
    native: &crate::service::NativeService,
) -> Result<()> {
    let result = checked(
        &mut crate::service::native_command(package, data, service_id, "install", true)?,
        "install managed Node service",
    )
    .await;
    if let Err(error) = result {
        if !native.installed
            && native.automatic_update_scheduled != Some(true)
            && let Ok(current) =
                crate::service::native_registration(package, data, service_id).await
            && !current.installed
        {
            let mut cleanup = crate::service::native_command(
                package,
                data,
                service_id,
                "uninstall-updater",
                false,
            )?;
            if let Err(cleanup_error) = checked(&mut cleanup, "remove the updater").await {
                return Err(error.context(format!("could not remove the updater after service installation failed: {cleanup_error:#}")));
            }
        }
        return Err(error);
    }
    Ok(())
}

pub(crate) fn desktop_policy_matches(data: &Path, root: &Path) -> Result<bool> {
    let root = fs::canonicalize(root)?;
    let Some(saved) = saved_policy(data)? else {
        return Ok(false);
    };
    if saved.install_root != root {
        return Ok(false);
    }
    installed(&root)?;
    Ok(true)
}

pub(crate) fn desktop_policy_compatible(data: &Path, root: &Path) -> Result<bool> {
    Ok(saved_policy(data)?.is_none_or(|saved| saved.install_root == root))
}

pub(crate) fn desktop_policy_uses_root(data: &Path, root: &Path) -> Result<bool> {
    Ok(saved_policy(data)?.is_some_and(|saved| saved.install_root == root))
}

pub(crate) fn desktop_policy_root(data: &Path) -> Result<Option<PathBuf>> {
    Ok(saved_policy(data)?.map(|saved| saved.install_root))
}

fn saved_policy(data: &Path) -> Result<Option<Policy>> {
    let path = data.join("update.json");
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.file_type().is_file()
            && metadata.len() <= 64 * 1024
            && privatefs::is_private(&path)?,
        "unsafe Node updater policy"
    );
    let saved: Policy =
        serde_json::from_slice(&fs::read(path)?).context("invalid update policy")?;
    Ok(Some(saved))
}

pub(crate) fn validate_desktop_package(package: &Path) -> Result<()> {
    manifest(package).map(|_| ())
}

pub(crate) fn package_release_version(package: &Path) -> Result<String> {
    Ok(manifest(package)?.version.to_string())
}

pub(crate) fn package_core_version(package: &Path) -> Result<String> {
    Ok(manifest(package)?.core_version.to_string())
}

pub(crate) fn switch_managed_current(managed_root: &Path, release: &Path) -> Result<()> {
    switch(managed_root, release)
}

fn switch(root: &Path, package: &Path) -> Result<()> {
    let root = fs::canonicalize(root)?;
    let package = fs::canonicalize(package)?;
    ensure!(
        package.starts_with(&root) && package != root,
        "package is outside installation"
    );
    manifest(&package)?;
    privatefs::point_dir_link(&package, &root.join("current"))
}

/// Stop, switch, start, and prove health. The journal stays prepared until `acknowledge`.
async fn handoff(
    policy: &Policy,
    data: &Path,
    service: &impl ServiceControl,
    journal: &mut Journal,
) -> Result<()> {
    service.stop().await?;
    let lock = wait_for_node_lock(data).await?;
    if journal.force {
        journal.state_reset = true;
        persist(&data.join("update-pending.json"), journal)?;
        reset_state_data(data)?;
    } else {
        let backup_dir = journal
            .backup
            .as_deref()
            .context("non-forced update journal requires a backup path")?;
        backup(data, backup_dir)?;
    }
    switch(&policy.install_root, &journal.candidate)?;
    drop(lock);
    service.start().await?;
    service
        .healthy(data, &journal.candidate, &journal.device_id)
        .await?;
    Ok(())
}

/// Confirm and open admission only after the caller has proved the final state.
async fn acknowledge(
    policy: &Policy,
    data: &Path,
    service: &impl ServiceControl,
    journal: &mut Journal,
) -> Result<()> {
    journal.phase = Phase::Confirmed;
    persist(&data.join("update-pending.json"), journal)?;
    service.commit(data, &journal.candidate).await?;
    retain_committed_artifacts(policy, data, journal);
    Ok(())
}

async fn activate(
    policy: &Policy,
    data: &Path,
    service: &impl ServiceControl,
    journal: &mut Journal,
) -> Result<()> {
    handoff(policy, data, service, journal).await?;
    acknowledge(policy, data, service, journal).await?;
    Ok(())
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum RecoveryMode {
    /// Ordinary CLI recovery follows `resume_service` in the journal.
    ResumeJournal,
    /// Desktop explicit recovery never starts or stops the service.
    KeepStopped,
}

async fn recover(policy: &Policy, data: &Path) -> Result<()> {
    if !data.join("update-pending.json").exists() {
        return Ok(());
    }
    let service = Service::load(data).await?;
    recover_with_service(policy, data, &service, RecoveryMode::ResumeJournal).await
}

fn read_pending_journal(path: &Path) -> Result<Option<Journal>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_file() && metadata.len() <= 64 * 1024,
        "invalid pending update journal"
    );
    Ok(Some(serde_json::from_slice(&fs::read(path)?)?))
}

pub(crate) fn record_stop_requested(data: &Path, expected_device_id: &str) -> Result<()> {
    let path = data.join("update-pending.json");
    if let Some(mut journal) = read_pending_journal(&path)? {
        ensure!(
            journal.device_id == expected_device_id,
            "update journal belongs to another node"
        );
        if journal.resume_service {
            journal.resume_service = false;
            persist(&path, &journal)?;
        }
    }
    Ok(())
}

fn validate_journal_package(package: &Path, root: &Path) -> Result<PathBuf> {
    ensure!(
        package.is_absolute()
            && fs::canonicalize(package)? == *package
            && package.starts_with(root)
            && package != root,
        "journal package path is outside installation"
    );
    manifest(package)?;
    Ok(package.to_path_buf())
}

async fn recover_with_service(
    policy: &Policy,
    data: &Path,
    service: &impl ServiceControl,
    mode: RecoveryMode,
) -> Result<()> {
    let pending = data.join("update-pending.json");
    let Some(mut journal) = read_pending_journal(&pending)? else {
        return Ok(());
    };
    let root = fs::canonicalize(&policy.install_root)?;
    if let Some(backup_dir) = &journal.backup {
        ensure!(
            backup_dir.parent() == Some(root.join("backups").as_path())
                && backup_dir.file_name().is_some_and(|name| !name.is_empty()),
            "journal backup path is outside installation"
        );
    } else {
        ensure!(
            journal.force,
            "non-forced update journal requires a backup path"
        );
    }
    for package in [&journal.previous, &journal.candidate] {
        validate_journal_package(package, &root)?;
    }
    ensure!(
        journal.device_id == service.device_id(data).await?,
        "update journal belongs to another node"
    );
    let confirmed = journal.phase == Phase::Confirmed;
    let wanted = if confirmed {
        journal.candidate.clone()
    } else {
        journal.previous.clone()
    };
    let keep_stopped = matches!(mode, RecoveryMode::KeepStopped) || !journal.resume_service;
    if keep_stopped {
        let _node_lock =
            lock_data_dir(data).context("stop the Node before recovering a stopped update")?;
        if !confirmed && journal.state_reset {
            reset_state_data(data)?;
        }
        if installed(&root)? != wanted {
            switch(&root, &wanted)?;
        }
        ensure!(
            installed(&root)? == wanted,
            "restored program does not match the journal"
        );
        fs::remove_file(&pending)?;
        privatefs::sync_dir(data)?;
        if confirmed {
            retain_committed_releases(policy, data, &journal);
        }
        eprintln!(
            "Recovered {} program; {}.",
            if confirmed { "confirmed" } else { "previous" },
            if journal.state_reset {
                "local state data was reset (no backup)"
            } else {
                "business data was kept"
            }
        );
        return Ok(());
    }
    if confirmed
        && installed(&root)? == wanted
        && service
            .healthy(data, &wanted, &journal.device_id)
            .await
            .is_ok()
    {
        service.commit(data, &journal.candidate).await?;
        retain_committed_artifacts(policy, data, &journal);
        return Ok(());
    }
    service.stop().await?;
    let lock = wait_for_node_lock(data).await?;
    if !confirmed && journal.state_reset {
        // Clear any schema/state written by the failed candidate before starting `previous`.
        reset_state_data(data)?;
    }
    switch(&root, &wanted)?;
    drop(lock);
    service.start().await?;
    service.healthy(data, &wanted, &journal.device_id).await?;
    journal.candidate = wanted;
    journal.phase = Phase::Confirmed;
    persist(&pending, &journal)?;
    service.commit(data, &journal.candidate).await?;
    if confirmed {
        retain_committed_artifacts(policy, data, &journal);
    }
    eprintln!(
        "Recovered {} program; {}.",
        if confirmed { "confirmed" } else { "previous" },
        if journal.state_reset {
            "local state data was reset (no backup)"
        } else {
            "business data was kept"
        }
    );
    Ok(())
}

fn desktop_managed_policy(managed_root: &Path) -> Result<Policy> {
    Ok(Policy {
        channel: Channel::Hourly,
        automatic: false,
        install_root: fs::canonicalize(managed_root)?,
    })
}

/// Reconcile an interrupted App-managed release. Status must not call this.
/// Desktop recovery runs only while Core reports a stopped Node.
pub(crate) async fn recover_desktop_managed(data: &Path, managed_root: &Path) -> Result<()> {
    let pending = data.join("update-pending.json");
    let metadata = match fs::symlink_metadata(&pending) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_file() && metadata.len() <= 64 * 1024,
        "invalid pending update journal"
    );
    let policy = desktop_managed_policy(managed_root)?;
    let journal: Journal = serde_json::from_slice(&fs::read(&pending)?)?;
    let current = installed(&policy.install_root)?;
    let inspected = inspect(data, &package_core(&current)?).await?;
    ensure!(
        inspected.status == NodeStatus::Stopped,
        "desktop_node_recovery_required"
    );
    inspected
        .require_identity(&NodeIdentity {
            data_dir: data.to_owned(),
            device_id: journal.device_id.clone(),
        })
        .context("update journal belongs to another node")?;
    let descriptor = crate::desktop_node::managed_service_for_data(data)?
        .context("stopped recovery requires this Desktop profile's managed Node receipt")?;
    inspected
        .require_identity(&NodeIdentity {
            data_dir: data.to_owned(),
            device_id: descriptor.device_id.clone(),
        })
        .context("Desktop Node identity changed since service installation")?;
    let service = Service::desktop(descriptor);
    recover_with_service(&policy, data, &service, RecoveryMode::KeepStopped).await
}

pub(crate) struct DesktopManagedRelease<'a> {
    pub managed_root: &'a Path,
    pub previous: PathBuf,
    pub candidate: PathBuf,
    pub device_id: String,
    pub resume_service: bool,
    /// The installed service program is already the managed `current` link.
    pub tracks_current: bool,
}

const DESKTOP_ACTIVATION_BUDGET: Duration = Duration::from_secs(60);

enum Admission {
    Idle,
    Busy,
}

/// The only writer of a prepared desktop journal. Busy admission leaves the data directory unchanged.
fn persist_after_admission(data: &Path, journal: &Journal, admission: Admission) -> Result<()> {
    match admission {
        Admission::Busy => bail!("update deferred; the node could not become idle"),
        Admission::Idle => persist(&data.join("update-pending.json"), journal)?,
    }
    Ok(())
}

fn discard_unswitched_prepare(data: &Path, root: &Path, previous: &Path) -> Result<()> {
    if installed(root)? == previous {
        let pending = data.join("update-pending.json");
        if pending.exists() {
            fs::remove_file(&pending)?;
            privatefs::sync_dir(data)?;
        }
    }
    Ok(())
}

fn prepare_backup_dir(backups: &Path) -> Result<()> {
    if !backups.exists() {
        fs::create_dir(backups)?;
    }
    ensure!(
        fs::symlink_metadata(backups)?.is_dir(),
        "backup directory must not be a symlink"
    );
    private_dir(backups)?;
    Ok(())
}

async fn switch_stopped(policy: &Policy, data: &Path, journal: &mut Journal) -> Result<File> {
    let lock = lock_data_dir(data).context("stop the Node before updating")?;
    if journal.force {
        journal.state_reset = true;
        persist(&data.join("update-pending.json"), journal)?;
        reset_state_data(data)?;
    } else {
        let backup_dir = journal
            .backup
            .as_deref()
            .context("non-forced update journal requires a backup path")?;
        backup(data, backup_dir)?;
    }
    switch(&policy.install_root, &journal.candidate)?;
    Ok(lock)
}

fn restore_stopped(policy: &Policy, journal: &Journal) -> Result<()> {
    if installed(&policy.install_root)? != journal.previous {
        switch(&policy.install_root, &journal.previous)?;
    }
    ensure!(
        installed(&policy.install_root)? == journal.previous,
        "restored program does not match the journal"
    );
    Ok(())
}

async fn reconcile_running(
    policy: &Policy,
    data: &Path,
    service: &impl ServiceControl,
    error: anyhow::Error,
) -> Result<()> {
    match recover_with_service(policy, data, service, RecoveryMode::ResumeJournal).await {
        Ok(()) => {
            bail!("update failed; previous program restored, data was kept: {error:#}")
        }
        Err(rollback) => bail!(
            "update failed: {error:#}; recovery also failed: {rollback:#}; keep update-pending.json and run update again"
        ),
    }
}

/// Drop a confirmed App-managed journal after the service registration reflects the new package.
pub(crate) fn complete_desktop_managed_release(data: &Path) -> Result<()> {
    let pending = data.join("update-pending.json");
    if !pending.exists() {
        return Ok(());
    }
    let journal: Journal = serde_json::from_slice(&fs::read(&pending)?)?;
    ensure!(
        journal.phase == Phase::Confirmed,
        "managed release was not confirmed"
    );
    fs::remove_file(pending)?;
    privatefs::sync_dir(data)?;
    if let Some(root) = journal.candidate.parent().and_then(Path::parent) {
        let policy = Policy {
            channel: Channel::Hourly,
            automatic: false,
            install_root: root.to_owned(),
        };
        retain_committed_releases(&policy, data, &journal);
    }
    Ok(())
}

/// Switch an App-managed runtime. `prove` runs before the journal is cleared.
/// A stopped release is refused when the service is not already registered to `current`.
pub(crate) async fn apply_desktop_managed_release<F, Fut>(
    data: &Path,
    release: DesktopManagedRelease<'_>,
    prove: F,
) -> Result<()>
where
    F: FnOnce(PathBuf) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    ensure!(
        release.tracks_current,
        "stopped node service is not registered to the current program"
    );
    let policy = desktop_managed_policy(release.managed_root)?;
    if data.join("update-pending.json").exists() && release.resume_service {
        let inspected = inspect(data, &package_core(&release.previous)?).await?;
        ensure!(
            inspected.status == NodeStatus::Stopped,
            "desktop_node_recovery_required"
        );
    }
    recover_desktop_managed(data, release.managed_root).await?;
    let root = fs::canonicalize(release.managed_root)?;
    ensure!(
        !root.starts_with(data),
        "managed runtime must not live inside node data"
    );
    manifest(&release.previous)?;
    manifest(&release.candidate)?;
    let backups = root.join("backups");
    let mut journal = Journal {
        phase: Phase::Prepared,
        previous: release.previous.clone(),
        candidate: release.candidate.clone(),
        device_id: release.device_id.clone(),
        backup: Some(backups.join(uuid::Uuid::new_v4().to_string())),
        resume_service: release.resume_service,
        force: false,
        state_reset: false,
    };
    if release.resume_service {
        let inspected = inspect(data, &package_core(&release.previous)?).await?;
        inspected
            .require_identity(&NodeIdentity {
                data_dir: data.to_owned(),
                device_id: release.device_id.clone(),
            })
            .context("running node identity changed")?;
        ensure!(
            inspected.status == NodeStatus::Running,
            "registered service and Core health disagree"
        );
        let lease = match maintenance::acquire(&inspected.maintenance_socket).await {
            Ok(lease) => lease,
            Err(error) if error.downcast_ref::<maintenance::Busy>().is_some() => {
                return persist_after_admission(data, &journal, Admission::Busy);
            }
            Err(error) => return Err(error.context("request node maintenance")),
        };
        let health = MaintenanceHealth {
            device_id: lease.health.device_id.clone(),
            version: lease.health.version.clone(),
        };
        ensure!(
            health.version == manifest(&release.previous)?.core_version.to_string(),
            "running node does not match current package"
        );
        ensure!(
            health.device_id == release.device_id,
            "running node identity changed"
        );
        prepare_backup_dir(&backups)?;
        if let Err(error) = persist_after_admission(data, &journal, Admission::Idle) {
            drop(lease);
            return Err(error);
        }
        let service = match Service::load(data).await {
            Ok(service) => service,
            Err(error) => {
                drop(lease);
                discard_unswitched_prepare(data, &root, &journal.previous)?;
                return Err(error);
            }
        };
        let handed = match tokio::time::timeout(
            DESKTOP_ACTIVATION_BUDGET,
            handoff(&policy, data, &service, &mut journal),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(anyhow::anyhow!(
                "desktop node update deadline expired before activation finished"
            )),
        };
        if let Err(error) = handed {
            if error.to_string().contains("deadline expired") {
                return Err(error);
            }
            return reconcile_running(&policy, data, &service, error).await;
        }
        if let Err(error) = prove(journal.candidate.clone()).await {
            return reconcile_running(&policy, data, &service, error).await;
        }
        acknowledge(&policy, data, &service, &mut journal).await?;
        drop(lease);
        return Ok(());
    }
    prepare_backup_dir(&backups)?;
    persist_after_admission(data, &journal, Admission::Idle)?;
    let _node_lock = match switch_stopped(&policy, data, &mut journal).await {
        Ok(lock) => lock,
        Err(error) => {
            discard_unswitched_prepare(data, &root, &journal.previous)?;
            return Err(error);
        }
    };
    if let Err(error) = prove(journal.candidate.clone()).await {
        if let Err(rollback) = restore_stopped(&policy, &journal) {
            return Err(error.context(rollback));
        }
        let pending = data.join("update-pending.json");
        if pending.exists() {
            fs::remove_file(pending)?;
            privatefs::sync_dir(data)?;
        }
        return Err(error);
    }
    journal.phase = Phase::Confirmed;
    persist(&data.join("update-pending.json"), &journal)?;
    complete_desktop_managed_release(data)?;
    Ok(())
}

async fn wait_for_node_lock(data: &Path) -> Result<File> {
    for _ in 0..150 {
        if let Ok(lock) = lock_data_dir(data) {
            return Ok(lock);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!("node did not release its data lock after stopping")
}

async fn healthy(data: &Path, package: &Path, device_id: &str) -> Result<()> {
    let version = manifest(package)?.core_version.to_string();
    let core = package_core(package)?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(1))
        .build()?;
    let mut last = String::new();
    let started = std::time::Instant::now();
    let deadline = started + Duration::from_secs(45);
    let mut attempts = 0_u32;
    while attempts < 150 && std::time::Instant::now() < deadline {
        attempts += 1;
        match inspect(data, &core).await {
            Ok(inspected) => {
                if inspected.status != NodeStatus::Running {
                    last = inspected
                        .error
                        .unwrap_or_else(|| "node is not running".into());
                } else if inspected.device_id != device_id || inspected.core_version != version {
                    bail!("started node has an unexpected version or identity");
                } else {
                    let health = maintenance::request(
                        &inspected.maintenance_socket,
                        vibeface_control::maintenance::MaintenanceCommand::Probe,
                    )
                    .await
                    .and_then(|response| {
                        let vibeface_control::maintenance::MaintenanceResponse::Probed(health) =
                            response
                        else {
                            bail!("node did not report healthy");
                        };
                        let health = MaintenanceHealth {
                            device_id: health.device_id,
                            version: health.version,
                        };
                        Ok(health)
                    });
                    match health {
                        Ok(health)
                            if health.device_id == device_id && health.version == version =>
                        {
                            if !inspected.http_enabled {
                                return Ok(());
                            }
                            let mut listen = inspected.listen;
                            if listen.ip().is_unspecified() {
                                listen.set_ip(if listen.is_ipv6() {
                                    Ipv6Addr::LOCALHOST.into()
                                } else {
                                    Ipv4Addr::LOCALHOST.into()
                                });
                            }
                            let url = format!("http://{listen}/api/info");
                            let host = format!(
                                "{}:{}",
                                if listen.is_ipv6() {
                                    "[::1]"
                                } else {
                                    "127.0.0.1"
                                },
                                listen.port()
                            );
                            match client
                                .get(&url)
                                .header(reqwest::header::HOST, &host)
                                .send()
                                .await
                            {
                                Ok(response) if response.status().is_success() => {
                                    if let Ok(info) = response.json::<serde_json::Value>().await {
                                        ensure!(
                                            info.get("device_id")
                                                .and_then(serde_json::Value::as_str)
                                                == Some(device_id)
                                                && info["version"] == version,
                                            "HTTP listener belongs to a different node or version"
                                        );
                                        return Ok(());
                                    }
                                    last = "invalid local HTTP health response".into();
                                }
                                Ok(response) => {
                                    last = format!(
                                        "local HTTP listener returned {}",
                                        response.status()
                                    )
                                }
                                Err(error) => last = error.to_string(),
                            }
                        }
                        Ok(_) => bail!("started node has an unexpected version or identity"),
                        Err(error) => last = error.to_string(),
                    }
                }
            }
            Err(error) => last = error.to_string(),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    bail!(
        "node failed its private health check after {attempts} attempts ({:.1}s): {last}",
        started.elapsed().as_secs_f32()
    )
}

fn owned_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir()
            && !metadata.is_symlink()
            && fs::canonicalize(path)? == path
            && privatefs::owned_by_current_account(path)?,
        "{} is not a directory owned by this account without links",
        path.display()
    );
    Ok(())
}

fn backup_directory(root: &Path) -> Result<PathBuf> {
    owned_directory(root)?;
    let backups = root.join("backups");
    match fs::symlink_metadata(&backups) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            privatefs::create_dir_new(&backups)?;
            privatefs::sync_dir(root)?;
        }
        Err(error) => return Err(error.into()),
    }
    owned_directory(&backups)?;
    privatefs::ensure_private(&backups, "the updater backup directory")?;
    Ok(backups)
}

fn backup_receipt(backups: &Path, backup: &Path) -> Result<PathBuf> {
    let name = backup
        .file_name()
        .and_then(|name| name.to_str())
        .context("backup directory has no name")?;
    ensure!(
        backup.parent() == Some(backups) && uuid::Uuid::parse_str(name)?.to_string() == name,
        "backup directory is outside the updater namespace"
    );
    Ok(backups.join(format!(".updater-{name}.json")))
}

fn retain_committed_artifacts(policy: &Policy, data: &Path, journal: &Journal) {
    // Recovery pins candidate to previous before committing a rollback; that backup is evidence.
    if journal.candidate == journal.previous {
        return;
    }
    retain_committed_releases(policy, data, journal);
    if journal.backup.is_some()
        && let Err(error) = prune_committed_backups(policy, data, journal)
    {
        eprintln!("Update committed; backup retention could not finish: {error:#}");
    }
}

fn retain_committed_releases(policy: &Policy, data: &Path, journal: &Journal) {
    if journal.candidate == journal.previous {
        return;
    }
    if let Err(error) = release::retain_committed(
        &policy.install_root,
        data,
        &journal.device_id,
        &journal.previous,
        &journal.candidate,
    ) {
        eprintln!("Update committed; release retention could not finish: {error:#}");
    }
}

fn prune_committed_backups(policy: &Policy, data: &Path, journal: &Journal) -> Result<()> {
    let Some(backup_dir) = &journal.backup else {
        return Ok(());
    };
    // A failed or interrupted activation keeps its whole snapshot and diagnostic journal.
    match fs::symlink_metadata(data.join("update-pending.json")) {
        Ok(_) => bail!("an activation journal still references this Node's backups"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let backups = backup_directory(&policy.install_root)?;
    let receipt = backup_receipt(&backups, backup_dir)?;
    owned_directory(backup_dir)?;
    privatefs::ensure_private(backup_dir, "the completed updater snapshot")?;
    let mut completed = Vec::new();
    for entry in fs::read_dir(&backups)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|name| name.strip_prefix(".updater-"))
            .and_then(|name| name.strip_suffix(".json"))
        else {
            continue;
        };
        let snapshot = backups.join(id);
        if backup_receipt(&backups, &snapshot).is_err()
            || owned_directory(&snapshot).is_err()
            || !privatefs::is_private(&snapshot)?
        {
            continue;
        }
        let Ok(bytes) = privatefs::read_private_bounded(&entry.path(), 4096, "backup receipt")
        else {
            continue;
        };
        let Ok(record) = serde_json::from_slice::<CommittedBackup>(&bytes) else {
            continue;
        };
        if record.data_dir == data && record.device_id == journal.device_id {
            completed.push((snapshot, entry.path(), record.sequence));
        }
    }
    if !completed.iter().any(|(path, _, _)| path == backup_dir) {
        let sequence = completed
            .iter()
            .map(|(_, _, sequence)| *sequence)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .context("updater backup sequence is exhausted")?;
        let record = CommittedBackup {
            data_dir: data.to_path_buf(),
            device_id: journal.device_id.clone(),
            sequence,
        };
        privatefs::create_durable(&receipt, &serde_json::to_vec(&record)?)?;
        completed.push((backup_dir.clone(), receipt, sequence));
    }
    completed.sort_by_key(|(path, _, sequence)| (path != backup_dir, std::cmp::Reverse(*sequence)));
    for (snapshot, receipt, _) in completed.into_iter().skip(BACKUP_RETENTION) {
        owned_directory(&snapshot)?;
        privatefs::ensure_private(&snapshot, "the old updater snapshot")?;
        fs::remove_dir_all(snapshot)?;
        fs::remove_file(receipt)?;
        privatefs::sync_dir(&backups)?;
    }
    Ok(())
}

/// Remove all local state data in `data` while preserving identity, configuration, TLS, keys, and locks.
fn reset_state_data(data: &Path) -> Result<()> {
    owned_directory(data)?;
    privatefs::ensure_private(data, "the node data directory")?;
    for entry in fs::read_dir(data)? {
        let entry = entry?;
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|name| PRESERVED_DATA_ENTRIES.contains(&name))
        {
            continue;
        }
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            remove_symlink(&path, &metadata)?;
        } else if metadata.file_type().is_dir() {
            fs::remove_dir_all(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
    }
    let epoch = format!(r#"{{"data_epoch":{}}}"#, vibeface_control::DATA_EPOCH);
    private_write(&data.join("data-epoch.json"), epoch.as_bytes())?;
    privatefs::sync_dir(data)
}

fn remove_symlink(path: &Path, metadata: &fs::Metadata) -> Result<()> {
    #[cfg(unix)]
    {
        let _ = metadata;
        fs::remove_file(path)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
        if metadata.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0 {
            fs::remove_dir(path)?;
        } else {
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

fn backup(source: &Path, destination: &Path) -> Result<()> {
    privatefs::create_dir_new(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = entry.path();
        let target = destination.join(entry.file_name());
        let metadata = fs::symlink_metadata(&path)?;
        // A local endpoint of a running Node holds no data to copy. Only Unix gives one a
        // directory entry; a Windows pipe has no name in the file system.
        #[cfg(unix)]
        if std::os::unix::fs::FileTypeExt::is_socket(&metadata.file_type()) {
            continue;
        }
        if metadata.is_symlink() {
            privatefs::copy_link(&path, &target)?;
        } else if metadata.is_dir() {
            backup(&path, &target)?;
        } else {
            ensure!(
                privatefs::is_plain_file(&metadata),
                "unsupported data file: {}",
                path.display()
            );
            fs::copy(&path, &target)?;
            privatefs::restrict_file(&target)?;
            fs::OpenOptions::new()
                .write(true)
                .open(target)?
                .sync_all()?;
        }
    }
    privatefs::sync_dir(destination)
}

async fn prepare_firewall(inspected: &Inspection, root: &Path, candidate: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        if inspected.listen.ip().is_loopback() {
            return Ok(());
        }
        let tool = "/usr/libexec/ApplicationFirewall/socketfilterfw";
        let state = Command::new(tool).arg("--getglobalstate").output().await?;
        ensure!(
            state.status.success(),
            "could not inspect application firewall before LAN update"
        );
        let state = String::from_utf8(state.stdout)?;
        if state.contains("State = 0") {
            return Ok(());
        }
        ensure!(
            state.contains("State = 1"),
            "unknown application firewall state; update deferred"
        );
        for binary in [
            candidate.join("vibeface"),
            candidate.join("vibeface-core"),
            root.join("current/vibeface"),
            root.join("current/vibeface-core"),
        ] {
            checked(
                Command::new(tool).arg("--add").arg(&binary),
                "retain this node's application firewall permission",
            )
            .await?;
            let permission = Command::new(tool)
                .arg("--getappblocked")
                .arg(&binary)
                .output()
                .await?;
            ensure!(
                permission.status.success()
                    && String::from_utf8(permission.stdout)?.contains("is permitted."),
                "application firewall did not permit the new node binary; old service was kept"
            );
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (inspected, root, candidate);
    Ok(())
}

async fn checked(command: &mut Command, action: &str) -> Result<()> {
    let mut child = command
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .with_context(|| action.to_owned())?;
    let status = tokio::time::timeout(Duration::from_secs(120), child.wait())
        .await
        .with_context(|| format!("timed out attempting to {action}"))??;
    ensure!(status.success(), "could not {action}: {status}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mark_runnable;
    use sha2::{Digest, Sha256};

    /// Writes a fixture service script that records the arguments it was handed.
    fn recording_service_script(package: &Path, installed: bool) -> PathBuf {
        let script = package.join(SERVICE_SCRIPT);
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        let native = serde_json::json!({"installed":installed,"running":false,"automatic_update_scheduled":false});
        #[cfg(unix)]
        {
            fs::write(&script, format!("#!/bin/sh\nif [ \"$1\" = verify-schedule ]; then echo '{native}'; else printf '%s\\n' \"$@\" > \"$0.args\"; fi\n")).unwrap();
            mark_runnable(&script);
        }
        #[cfg(windows)]
        fs::write(
            &script,
            format!("if ($args[0] -eq 'verify-schedule') {{ '{native}' }} else {{ $args | Set-Content -LiteralPath \"$PSCommandPath.args\" }}\r\n"),
        )
        .unwrap();
        script
    }

    /// What the script `recording_service_script` wrote was handed.
    fn recorded_arguments(script: &Path) -> String {
        let mut name = script.file_name().unwrap().to_owned();
        name.push(".args");
        fs::read_to_string(script.with_file_name(name))
            .unwrap()
            .replace("\r\n", "\n")
    }

    #[test]
    fn updater_timer_command_uses_desktop_service_identity_when_present() {
        let root = sandbox();
        let data = root.join("data");
        private_dir(&data).unwrap();
        let package = package(&root, "1.0.0");
        privatefs::link_dir(&package, &root.join("current")).unwrap();
        let policy = Policy {
            channel: Channel::Hourly,
            automatic: true,
            install_root: root.clone(),
        };
        let command = timer_command(&policy, &data, Some("desktop-a1b2")).unwrap();
        let args: Vec<_> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--service-id", "desktop-a1b2"])
        );
        assert!(args.windows(2).any(|pair| {
            pair == [
                "--data-dir",
                crate::service::script_os_argument(&data)
                    .to_string_lossy()
                    .as_ref(),
            ]
        }));
        let legacy = timer_command(&policy, &data, None).unwrap();
        assert!(!legacy.as_std().get_args().any(|arg| arg == "--service-id"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn device_id_journal_uses_only_the_current_field() -> Result<()> {
        let wire = r#"{"phase":"prepared","previous":"old","candidate":"new","device_id":"device","backup":"backup","resume_service":true,"force":false,"state_reset":false}"#;
        let journal: Journal = serde_json::from_str(wire)?;
        assert_eq!(journal.device_id, "device");
        assert_eq!(serde_json::to_string(&journal)?, wire);
        assert!(serde_json::from_str::<Journal>(&wire.replace("device_id", "node_id")).is_err());
        let forced_wire = r#"{"phase":"prepared","previous":"old","candidate":"new","device_id":"device","backup":null,"resume_service":true,"force":true,"state_reset":true}"#;
        let forced: Journal = serde_json::from_str(forced_wire)?;
        assert!(forced.force && forced.state_reset && forced.backup.is_none());
        assert_eq!(serde_json::to_string(&forced)?, forced_wire);
        Ok(())
    }

    fn sandbox() -> PathBuf {
        // Unix keeps the parent short because a local endpoint a test binds inside it has a
        // length limit of its own.
        #[cfg(unix)]
        let parent = PathBuf::from("/tmp");
        #[cfg(windows)]
        let parent = std::env::temp_dir();
        let directory = parent.join(format!("vibeface-updater-{}", uuid::Uuid::new_v4()));
        privatefs::create_dir_new(&directory).unwrap();
        fs::canonicalize(directory).unwrap()
    }

    // A fixture program here is a shell script, which only Unix can run. Windows runs the
    // real programs through `scripts/verify-windows-node.py` instead.
    #[cfg(unix)]
    #[tokio::test]
    async fn update_health_inspects_the_candidate_core() -> Result<()> {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use vibeface_bridge::platform::ipc::{Endpoint, Listener};

        let root = sandbox();
        let candidate = package(&root, "9.0.0");
        privatefs::point_dir_link(&candidate, &root.join("current"))?;
        let data = root.join("data");
        private_dir(&data)?;
        let marker = root.join("candidate-inspected");
        let response = serde_json::json!({"ok":true,"result":{
            "status":"running","device_id":"b".repeat(64),"data_dir":data,
            "maintenance_socket":root.join("socket"),"listen":"127.0.0.1:4790",
            "web_enabled":false,"http_enabled":false,
            "version":"9.0.0","core_version":"9.0.0", "local_listen":"127.0.0.1:4791",
            "public_url":"http://127.0.0.1:4790", "write_state":null,"error":null,
            "mesh":{"enabled":false,"network":"vibeface","records":null,"neighbors":null},"peers":[]
        }});
        let mut old_inspect = response["result"].clone();
        old_inspect.as_object_mut().unwrap().remove("core_version");
        assert!(serde_json::from_value::<Inspection>(old_inspect).is_err());
        let core = candidate.join(PROGRAMS[1]);
        fs::write(
            &core,
            format!(
                "#!/bin/sh\ncat >/dev/null\nprintf '%s' \"$0\" >'{}'\nprintf '%s\\n' '{}'\n",
                marker.display(),
                response
            ),
        )?;
        mark_runnable(&core);
        let error = healthy(
            &data,
            &candidate,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        )
        .await
        .unwrap_err();
        assert!(marker.exists(), "health must execute the candidate Core");
        #[cfg(target_os = "macos")]
        assert_eq!(
            PathBuf::from(fs::read_to_string(&marker)?),
            root.join("service-runtime/vibeface-core")
        );
        assert!(error.to_string().contains("unexpected version or identity"));
        for (case, (web_enabled, http_enabled, http_device, succeeds)) in [
            (false, false, "other", true),
            (
                true,
                true,
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                true,
            ),
            (
                false,
                true,
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                true,
            ),
            (false, true, "other", false),
        ]
        .into_iter()
        .enumerate()
        {
            // Preserve a short TMPDIR alias for the Unix socket path limit.
            let socket_root = std::env::temp_dir().join(root.file_name().unwrap());
            let endpoint = Endpoint::in_private_dir(&socket_root, &format!("health-{case}.sock"))?;
            let mut listener = Listener::bind(&endpoint).await?;
            let maintenance_server = tokio::spawn(async move {
                let mut stream = listener.accept().await?;
                while stream.read_u8().await? != b'\n' {}
                let response = serde_json::json!({
                    "protocol":maintenance::PROTOCOL,"status":"healthy",
                    "health":{"device_id":"a".repeat(64),"version":"9.0.0","web_enabled":false,"http_enabled":false}
                });
                stream.write_all(&serde_json::to_vec(&response)?).await?;
                stream.write_all(b"\n").await?;
                Ok::<_, anyhow::Error>(())
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let listen = listener.local_addr()?;
            let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let received = requests.clone();
            let http_server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await?;
                received.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut request = [0_u8; 4096];
                let _request_bytes = stream.read(&mut request).await?;
                let body = serde_json::json!({"device_id":http_device,"version":"9.0.0"});
                let body = serde_json::to_vec(&body)?;
                stream
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await?;
                stream.write_all(&body).await?;
                Ok::<_, anyhow::Error>(())
            });
            let response = serde_json::json!({"ok":true,"result":{
                "status":"running","device_id":"a".repeat(64),"data_dir":data,
                "maintenance_socket":endpoint.path(),"listen":listen,
                "web_enabled":web_enabled,"http_enabled":http_enabled,
                "version":"9.0.0","core_version":"9.0.0", "local_listen":"127.0.0.1:4791",
            "public_url":"http://127.0.0.1:4790", "write_state":null,"error":null,
            "mesh":{"enabled":false,"network":"vibeface","records":null,"neighbors":null},"peers":[]
            }});
            fs::write(
                &core,
                format!("#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{response}'\n"),
            )?;
            let result = tokio::time::timeout(
                Duration::from_secs(3),
                healthy(
                    &data,
                    &candidate,
                    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                ),
            )
            .await?;
            maintenance_server.await??;
            if http_enabled {
                http_server.await??;
            } else {
                http_server.abort();
            }
            assert_eq!(
                requests.load(std::sync::atomic::Ordering::SeqCst),
                usize::from(http_enabled),
                "web={web_enabled}, http={http_enabled}"
            );
            assert_eq!(result.is_ok(), succeeds);
            if let Err(error) = result {
                assert!(error.to_string().contains("HTTP listener belongs"));
            }
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }

    fn package(root: &Path, version: &str) -> PathBuf {
        let directory = root.join("releases").join(version);
        fs::create_dir_all(directory.join("scripts")).unwrap();
        fs::write(directory.join(PROGRAMS[0]), b"binary").unwrap();
        fs::write(directory.join(PROGRAMS[1]), b"core").unwrap();
        fs::create_dir(directory.join("web")).unwrap();
        fs::write(directory.join("web/index.html"), b"web").unwrap();
        fs::write(directory.join(SERVICE_SCRIPT), b"script").unwrap();
        mark_runnable(&directory.join(PROGRAMS[0]));
        mark_runnable(&directory.join(PROGRAMS[1]));
        fs::write(
            directory.join("BUILD-INFO.json"),
            serde_json::to_vec(&build_info(version)).unwrap(),
        )
        .unwrap();
        directory
    }

    fn sealed_package(root: &Path, version: &str) -> PathBuf {
        let directory = package(root, version);
        let checksums = [
            PROGRAMS[0],
            PROGRAMS[1],
            SERVICE_SCRIPT,
            "web/index.html",
            "BUILD-INFO.json",
        ]
        .into_iter()
        .map(|name| {
            let hash = Sha256::digest(fs::read(directory.join(name)).unwrap());
            format!("{}  {name}\n", hex::encode(hash))
        })
        .collect::<String>();
        fs::write(directory.join("FILES.sha256"), checksums).unwrap();
        directory
    }

    fn build_info(version: &str) -> serde_json::Value {
        let suffix = match std::env::consts::OS {
            "macos" => "apple-darwin",
            "linux" => "unknown-linux-gnu",
            "windows" => "pc-windows-msvc",
            other => panic!("unsupported test platform: {other}"),
        };
        serde_json::json!({
            "version": version, "target": format!("{}-{suffix}", std::env::consts::ARCH), "source_commit": "a".repeat(40),
            "core_version": version, "core_source_commit": "a".repeat(40),
            "app_version": version, "app_source_commit": "a".repeat(40),
            "update_protocol": vibeface_control::UPDATE_PROTOCOL,
            "data_epoch": vibeface_control::DATA_EPOCH,
        })
    }

    #[tokio::test]
    async fn configuration_requires_updates_and_does_not_install_a_timer_for_an_uninstalled_node()
    -> Result<()> {
        let root = sandbox();
        let data = root.join("data");
        private_dir(&data)?;
        fs::write(data.join("identity.json"), b"opaque identity fixture")?;
        let package = package(&root, "1.0.0");
        privatefs::link_dir(&package, &root.join("current"))?;
        let installer = recording_service_script(&package, false);

        assert!(
            run(Update {
                action: Action::Status(Data {
                    data_dir: data.clone()
                }),
            })
            .await
            .is_err()
        );
        let error = run(Update {
            action: Action::Configure {
                channel: Channel::Hourly,
                automatic: false,
                install_root: root.clone(),
                data: Data {
                    data_dir: data.clone(),
                },
            },
        })
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("automatic updates are required"),
            "{error:#}"
        );
        assert!(!data.join("update.json").exists());
        run(Update {
            action: Action::Configure {
                channel: Channel::Hourly,
                automatic: true,
                install_root: root.clone(),
                data: Data {
                    data_dir: data.clone(),
                },
            },
        })
        .await?;
        let saved = policy(&data)?;
        assert!(saved.automatic);
        assert_eq!(saved.channel, Channel::Hourly);
        assert_eq!(service_update_schedule(&saved, &data).await?, Some(false));
        assert!(
            !installer
                .with_file_name(format!(
                    "{}.args",
                    installer.file_name().unwrap().to_string_lossy()
                ))
                .exists()
        );

        recording_service_script(&package, true);
        run(Update {
            action: Action::Configure {
                channel: Channel::Stable,
                automatic: true,
                install_root: root.clone(),
                data: Data {
                    data_dir: data.clone(),
                },
            },
        })
        .await?;
        assert_eq!(policy(&data)?.channel, Channel::Stable);
        assert_eq!(
            recorded_arguments(&installer),
            format!(
                "install-updater\n--data-dir\n{}\n--binary\n{}\n",
                crate::service::script_os_argument(&data).display(),
                crate::service::script_os_argument(&root.join("current").join(PROGRAMS[0]))
                    .display(),
            )
        );
        run(Update {
            action: Action::Status(Data { data_dir: data }),
        })
        .await?;
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn installing_managed_service_uses_its_release_channel_and_upgrades_legacy_policy()
    -> Result<()> {
        let root = sandbox();
        let data = root.join("data");
        private_dir(&data)?;
        let package = sealed_package(&root, "1.0.0-hourly.2026111701");
        privatefs::link_dir(&package, &root.join("current"))?;
        assert_eq!(
            service_install_root(&data, &package.join(PROGRAMS[0]))?,
            root
        );
        assert_eq!(bind_install_root(&data, &root)?.channel, Channel::Hourly);

        let mut legacy = policy(&data)?;
        legacy.channel = Channel::Stable;
        legacy.automatic = false;
        persist(&data.join("update.json"), &legacy)?;
        let script = recording_service_script(&package, true);
        let service_id = Some("desktop-abcd");
        let registration =
            crate::service::native_registration(&root.join("current"), &data, service_id).await?;
        ensure_service_updates(&data, &root, service_id, &registration).await?;
        let updated = policy(&data)?;
        assert!(updated.automatic);
        assert_eq!(updated.channel, Channel::Stable);
        assert_eq!(updated.install_root, root);
        let args = recorded_arguments(&script);
        assert!(args.starts_with("install-updater\n"));
        assert!(args.contains("\n--service-id\ndesktop-abcd\n"));
        assert!(!args.contains("\nstart\n"));
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn scheduled_apply_leaves_stopped_and_uninstalled_nodes_stopped() -> Result<()> {
        let root = sandbox();
        let data = root.join("data");
        private_dir(&data)?;
        let package = package(&root, "1.0.0");
        privatefs::link_dir(&package, &root.join("current"))?;
        assert_eq!(bind_install_root(&data, &root)?.channel, Channel::Stable);
        let identity = data.join("identity.json");
        private_write(&identity, b"identity fixture")?;

        for installed in [true, false] {
            let installer = recording_service_script(&package, installed);
            run(Update {
                action: Action::Apply {
                    automatic: true,
                    force: false,
                    data: Data {
                        data_dir: data.clone(),
                    },
                },
            })
            .await?;
            assert!(
                !installer
                    .with_file_name(format!(
                        "{}.args",
                        installer.file_name().unwrap().to_string_lossy()
                    ))
                    .exists()
            );
            assert_eq!(fs::read(&identity)?, b"identity fixture");
            assert!(!data.join("update-pending.json").exists());
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn npm_installation_requires_matching_package_metadata() {
        let root = sandbox();
        let original = package(&root, "1.2.3-hourly.2026101909");
        assert_eq!(npm_install_root(&original.join(PROGRAMS[0])).unwrap(), None);
        fs::create_dir_all(root.join("vendor")).unwrap();
        let target = if cfg!(windows) {
            "x86_64-pc-windows-msvc"
        } else {
            "aarch64-apple-darwin"
        };
        let native = root.join("vendor").join(target);
        fs::rename(original, &native).unwrap();
        fs::create_dir(root.join("bin")).unwrap();
        fs::write(root.join("bin/vibeface.mjs"), b"launcher").unwrap();
        fs::write(
            root.join("package.json"),
            r#"{"name":"@leaperone/vibeface","version":"1.2.3-hourly.2026101909"}"#,
        )
        .unwrap();
        assert_eq!(
            npm_install_root(&native.join(PROGRAMS[0])).unwrap(),
            Some(root.clone())
        );
        for metadata in [
            r#"{"name":"another-package","version":"1.2.3-hourly.2026101909"}"#,
            r#"{"name":"vibeface","version":"1.2.3-hourly.2026101909"}"#,
            r#"{"name":"@leaperone/vibeface","version":"2.0.0"}"#,
            r#"{"name":"@leaperone/vibeface"}"#,
        ] {
            fs::write(root.join("package.json"), metadata).unwrap();
            assert!(npm_install_root(&native.join(PROGRAMS[0])).is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn managed_switch_is_confined_and_preserves_previous_package() {
        let root = sandbox();
        let old = package(&root, "1.0.0");
        let new = package(&root, "1.1.0");
        privatefs::link_dir(&old, &root.join("current")).unwrap();
        assert_eq!(installed(&root).unwrap(), old);
        let data = root.join("data");
        fs::create_dir(&data).unwrap();
        persist(
            &data.join("update.json"),
            &Policy {
                install_root: root.clone(),
                channel: Channel::Stable,
                automatic: false,
            },
        )
        .unwrap();
        assert_eq!(
            service_install_root(&data, &old.join(PROGRAMS[0])).unwrap(),
            root
        );
        switch(&root, &new).unwrap();
        assert_eq!(installed(&root).unwrap(), new);
        assert!(old.join(PROGRAMS[0]).is_file());
        let outside = sandbox();
        let escaped = package(&outside, "2.0.0");
        assert!(switch(&root, &escaped).is_err());
        assert_eq!(installed(&root).unwrap(), new);
        for field in ["data_epoch", "update_protocol"] {
            for value in [0, 2, 12] {
                let mut build = build_info("1.0.0");
                build[field] = serde_json::json!(value);
                fs::write(
                    old.join("BUILD-INFO.json"),
                    serde_json::to_vec(&build).unwrap(),
                )
                .unwrap();
                assert!(
                    manifest(&old)
                        .unwrap_err()
                        .to_string()
                        .contains("current update protocol and data epoch")
                );
            }
        }
        let mut build = build_info("1.0.0");
        build["legacy"] = serde_json::json!(true);
        fs::write(
            old.join("BUILD-INFO.json"),
            serde_json::to_vec(&build).unwrap(),
        )
        .unwrap();
        assert!(manifest(&old).is_err());
        fs::write(old.join("BUILD-INFO.json"), r#"{"version":"1.0.0"}"#).unwrap();
        assert!(manifest(&old).is_err());
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn private_backup_keeps_wal_and_links_without_following_them() {
        use std::os::unix::{fs::PermissionsExt, net::UnixListener};
        let root = sandbox();
        let data = root.join("data");
        private_dir(&data).unwrap();
        fs::write(data.join("node.sqlite3"), b"db").unwrap();
        fs::write(data.join("node.sqlite3-wal"), b"wal").unwrap();
        std::os::unix::fs::symlink("missing-private-target", data.join("link")).unwrap();
        let _socket = UnixListener::bind(data.join("maintenance.sock")).unwrap();
        let destination = root.join("backup");
        backup(&data, &destination).unwrap();
        assert_eq!(
            fs::read(destination.join("node.sqlite3-wal")).unwrap(),
            b"wal"
        );
        assert_eq!(
            fs::read_link(destination.join("link")).unwrap(),
            Path::new("missing-private-target")
        );
        assert!(!destination.join("maintenance.sock").exists());
        assert_eq!(
            fs::metadata(destination.join("node.sqlite3"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(fs::read(data.join("node.sqlite3")).unwrap(), b"db");
        fs::remove_dir_all(root).unwrap();
    }

    // Windows has no socket file to skip and no link a copy may follow except a directory
    // link, so the same guarantees are checked against what it does have.
    #[cfg(windows)]
    #[test]
    fn private_backup_keeps_wal_and_links_without_following_them() {
        let root = sandbox();
        let data = root.join("data");
        private_dir(&data).unwrap();
        fs::write(data.join("node.sqlite3"), b"db").unwrap();
        fs::write(data.join("node.sqlite3-wal"), b"wal").unwrap();
        let elsewhere = root.join("elsewhere");
        private_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("not-business-data"), b"outside").unwrap();
        privatefs::link_dir(&elsewhere, &data.join("link")).unwrap();
        let destination = root.join("backup");
        backup(&data, &destination).unwrap();
        assert_eq!(
            fs::read(destination.join("node.sqlite3-wal")).unwrap(),
            b"wal"
        );
        assert_eq!(
            privatefs::read_dir_link(&destination.join("link")).unwrap(),
            elsewhere
        );
        assert!(
            !destination.join("link/not-business-data").is_file()
                || privatefs::is_dir_link(&destination.join("link")).unwrap(),
            "a copy must carry the link across instead of reading through it"
        );
        privatefs::ensure_private(&destination.join("node.sqlite3"), "the copied database")
            .unwrap();
        assert_eq!(fs::read(data.join("node.sqlite3")).unwrap(), b"db");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn task_definitions_match_only_the_managed_data_dir() {
        let definition = |command: &str, arguments: &str| {
            format!(
                "<Task><Actions><Exec><Command>{command}</Command>\
                 <Arguments>{arguments}</Arguments></Exec></Actions></Task>"
            )
        };
        let data = Path::new("C:\\Users\\someone\\My Node");
        let line = task_command_line(
            definition(
                "C:\\Program Files\\Vibeface\\vibeface.exe",
                "serve --data-dir &quot;C:\\Users\\someone\\My Node&quot;",
            )
            .as_bytes(),
        )
        .unwrap();
        assert!(task_data_matches(&line, data));
        assert!(!task_data_matches(&line, Path::new("C:\\Users\\someone")));
        let twice = task_command_line(
            definition(
                "C:\\Program Files\\Vibeface\\vibeface.exe",
                "serve --data-dir &quot;C:\\elsewhere&quot; --data-dir &quot;C:\\Users\\someone\\My Node&quot;",
            )
            .as_bytes(),
        )
        .unwrap();
        assert!(!task_data_matches(&twice, data));
        let other_verb = task_command_line(
            definition(
                "C:\\Program Files\\Vibeface\\vibeface.exe",
                "update apply --data-dir &quot;C:\\Users\\someone\\My Node&quot;",
            )
            .as_bytes(),
        )
        .unwrap();
        assert!(!task_data_matches(&other_verb, data));
        let mut utf16: Vec<u8> = vec![0xff, 0xfe];
        for unit in definition(
            "vibeface.exe",
            "serve --data-dir &quot;C:\\Users\\someone\\My Node&quot;",
        )
        .encode_utf16()
        {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        assert!(task_data_matches(&task_command_line(&utf16).unwrap(), data));
        assert!(task_command_line(b"<Task></Task>").is_err());
    }

    #[test]
    fn service_paths_match_only_the_managed_data_dir() {
        let root = sandbox();
        let data = root.join("data");
        fs::create_dir(&data).unwrap();
        let args = vec![
            "/private/wrapper".into(),
            "serve".into(),
            "--data-dir".into(),
            data.to_string_lossy().into(),
        ];
        assert!(service_data_matches(&args, &data));
        assert!(!service_data_matches(&args, &root));
        fs::remove_dir_all(root).unwrap();
    }

    struct FakeService {
        candidate: PathBuf,
        failure: &'static str,
        starts: std::sync::atomic::AtomicUsize,
        stops: std::sync::atomic::AtomicUsize,
    }

    impl ServiceControl for FakeService {
        async fn stop(&self) -> Result<()> {
            self.stops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ensure!(self.failure != "stop", "simulated uncertain service stop");
            Ok(())
        }
        async fn start(&self) -> Result<()> {
            let attempt = self
                .starts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ensure!(
                self.failure != "start" || attempt != 0,
                "simulated service start failure"
            );
            Ok(())
        }
        async fn healthy(&self, data: &Path, package: &Path, _: &str) -> Result<()> {
            ensure!(
                data.join("update-pending.json").exists(),
                "admission must remain closed until the program is healthy"
            );
            ensure!(
                self.failure != "health" || package != self.candidate,
                "simulated unhealthy candidate"
            );
            Ok(())
        }
        async fn device_id(&self, _: &Path) -> Result<String> {
            Ok("device".into())
        }
        async fn commit(&self, data: &Path, package: &Path) -> Result<()> {
            let pending = data.join("update-pending.json");
            let journal: Journal = serde_json::from_slice(&fs::read(&pending)?)?;
            assert_eq!(package, journal.candidate);
            ensure!(
                journal.phase == Phase::Confirmed,
                "only a confirmed activation can open admission"
            );
            fs::remove_file(pending)?;
            privatefs::sync_dir(data)?;
            Ok(())
        }
    }

    fn activation_fixture() -> (Policy, PathBuf, Journal) {
        let root = sandbox();
        let data = root.join("data");
        private_dir(&data).unwrap();
        private_dir(&root.join("backups")).unwrap();
        fs::write(data.join("identity.json"), b"opaque identity fixture").unwrap();
        fs::write(data.join("config.json"), b"opaque config fixture").unwrap();
        fs::write(data.join("node.sqlite3"), b"tasks-and-deduplication").unwrap();
        fs::write(data.join("node.sqlite3-wal"), b"uncheckpointed-events").unwrap();
        let previous = package(&root, "1.0.0");
        let candidate = package(&root, "1.1.0");
        privatefs::link_dir(&previous, &root.join("current")).unwrap();
        let journal = Journal {
            phase: Phase::Prepared,
            previous,
            candidate,
            device_id: "device".into(),
            backup: Some(root.join("backups").join(uuid::Uuid::new_v4().to_string())),
            resume_service: true,
            force: false,
            state_reset: false,
        };
        persist(&data.join("update-pending.json"), &journal).unwrap();
        (
            Policy {
                install_root: root,
                channel: Channel::Stable,
                automatic: false,
            },
            data,
            journal,
        )
    }

    #[tokio::test]
    async fn activation_failures_restore_program_without_restoring_business_data() {
        for failure in ["backup", "start", "health"] {
            let (policy, data, mut journal) = activation_fixture();
            let filenames = [
                "identity.json",
                "config.json",
                "node.sqlite3",
                "node.sqlite3-wal",
            ];
            let before: Vec<_> = filenames
                .iter()
                .map(|name| fs::read(data.join(name)).unwrap())
                .collect();
            if failure == "backup" {
                fs::create_dir(journal.backup.as_ref().unwrap()).unwrap();
            }
            let service = FakeService {
                candidate: journal.candidate.clone(),
                failure,
                starts: std::sync::atomic::AtomicUsize::new(0),
                stops: std::sync::atomic::AtomicUsize::new(0),
            };
            assert!(
                activate(&policy, &data, &service, &mut journal)
                    .await
                    .is_err()
            );
            if failure == "backup" {
                assert_eq!(installed(&policy.install_root).unwrap(), journal.previous);
            }
            recover_with_service(&policy, &data, &service, RecoveryMode::ResumeJournal)
                .await
                .unwrap();
            assert_eq!(installed(&policy.install_root).unwrap(), journal.previous);
            assert!(!data.join("update-pending.json").exists());
            assert!(
                !backup_receipt(
                    &policy.install_root.join("backups"),
                    journal.backup.as_ref().unwrap(),
                )
                .unwrap()
                .exists(),
                "a restored failure keeps its snapshot as diagnostics"
            );
            for (name, bytes) in filenames.iter().zip(before) {
                assert_eq!(fs::read(data.join(name)).unwrap(), bytes);
            }
            fs::remove_dir_all(policy.install_root).unwrap();
        }
    }

    #[tokio::test]
    async fn interrupted_prepared_activation_rolls_back_but_confirmed_never_does() {
        let (policy, data, mut journal) = activation_fixture();
        let service = FakeService {
            candidate: journal.candidate.clone(),
            failure: "none",
            starts: std::sync::atomic::AtomicUsize::new(0),
            stops: std::sync::atomic::AtomicUsize::new(0),
        };
        let lock = update_lock(&data).unwrap();
        assert!(update_lock(&data).is_err());
        switch(&policy.install_root, &journal.candidate).unwrap();
        recover_with_service(&policy, &data, &service, RecoveryMode::ResumeJournal)
            .await
            .unwrap();
        assert_eq!(installed(&policy.install_root).unwrap(), journal.previous);
        journal.phase = Phase::Confirmed;
        persist(&data.join("update-pending.json"), &journal).unwrap();
        recover_with_service(&policy, &data, &service, RecoveryMode::ResumeJournal)
            .await
            .unwrap();
        assert_eq!(installed(&policy.install_root).unwrap(), journal.candidate);
        assert!(!data.join("update-pending.json").exists());
        assert_eq!(
            fs::read(data.join("node.sqlite3")).unwrap(),
            b"tasks-and-deduplication"
        );
        drop(lock);
        assert!(update_lock(&data).is_ok());
        fs::remove_dir_all(policy.install_root).unwrap();
    }

    #[tokio::test]
    async fn desktop_stopped_managed_release_switches_without_service_restart() {
        let (policy, data, journal) = activation_fixture();
        fs::remove_file(data.join("update-pending.json")).unwrap();
        let pending = data.join("update-pending.json");
        let preserved = [
            data.join("identity.json"),
            data.join("config.json"),
            data.join("node.sqlite3"),
            data.join("node.sqlite3-wal"),
        ];
        let before: Vec<_> = preserved
            .iter()
            .map(|path| fs::read(path).unwrap())
            .collect();
        let policy_bytes = br#"{"channel":"hourly","automatic":false}"#.to_vec();
        fs::write(data.join("update.json"), &policy_bytes).unwrap();
        fs::write(data.join("providers.json"), b"provider-material").unwrap();
        let release = super::DesktopManagedRelease {
            managed_root: &policy.install_root,
            previous: journal.previous.clone(),
            candidate: journal.candidate.clone(),
            device_id: journal.device_id.clone(),
            resume_service: false,
            tracks_current: true,
        };
        let during_proof = pending.clone();
        let locked_data = data.clone();
        super::apply_desktop_managed_release(&data, release, move |_| {
            let during_proof = during_proof.clone();
            async move {
                assert!(
                    lock_data_dir(&locked_data).is_err(),
                    "a concurrent Core cannot start during final proof"
                );
                assert!(during_proof.exists());
                let stored: Journal =
                    serde_json::from_slice(&fs::read(&during_proof).unwrap()).unwrap();
                assert_eq!(stored.phase, Phase::Prepared);
                assert!(!stored.resume_service);
                Ok(())
            }
        })
        .await
        .unwrap();
        assert_eq!(installed(&policy.install_root).unwrap(), journal.candidate);
        assert!(!pending.exists());
        for (path, bytes) in preserved.iter().zip(before) {
            assert_eq!(fs::read(path).unwrap(), bytes);
        }
        assert_eq!(fs::read(data.join("update.json")).unwrap(), policy_bytes);
        assert_eq!(
            fs::read(data.join("providers.json")).unwrap(),
            b"provider-material"
        );
        fs::remove_dir_all(policy.install_root).unwrap();
    }

    #[tokio::test]
    async fn successful_update_backs_up_data_and_confirmed_recovery_does_not_restart() {
        let (policy, data, mut journal) = activation_fixture();
        let service = FakeService {
            candidate: journal.candidate.clone(),
            failure: "none",
            starts: std::sync::atomic::AtomicUsize::new(0),
            stops: std::sync::atomic::AtomicUsize::new(0),
        };
        activate(&policy, &data, &service, &mut journal)
            .await
            .unwrap();
        assert_eq!(installed(&policy.install_root).unwrap(), journal.candidate);
        assert!(!data.join("update-pending.json").exists());
        let initial_backup = journal.backup.clone().unwrap();
        assert_eq!(
            fs::read(initial_backup.join("node.sqlite3-wal")).unwrap(),
            b"uncheckpointed-events"
        );
        assert_eq!(
            fs::read(initial_backup.join("identity.json")).unwrap(),
            fs::read(data.join("identity.json")).unwrap()
        );
        fs::write(data.join("node.sqlite3"), b"new-user-writes-must-survive").unwrap();
        persist(&data.join("update-pending.json"), &journal).unwrap();
        recover_with_service(&policy, &data, &service, RecoveryMode::ResumeJournal)
            .await
            .unwrap();
        assert_eq!(service.starts.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(service.stops.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            fs::read(data.join("node.sqlite3")).unwrap(),
            b"new-user-writes-must-survive"
        );
        let backups = policy.install_root.join("backups");
        let receipt = backup_receipt(&backups, &initial_backup).unwrap();
        let record: CommittedBackup = serde_json::from_slice(&fs::read(receipt).unwrap()).unwrap();
        assert_eq!(record.data_dir, data);
        assert_eq!(record.device_id, journal.device_id);
        let mut successful = vec![initial_backup];
        let unknown = backups.join(uuid::Uuid::new_v4().to_string());
        private_dir(&unknown).unwrap();
        fs::write(unknown.join("keep"), b"unknown snapshot").unwrap();
        let mut other_nodes = Vec::new();
        for (data_dir, device_id) in [
            (data.clone(), "other-device"),
            (data.with_file_name("other-node-data"), "device"),
        ] {
            let snapshot = backups.join(uuid::Uuid::new_v4().to_string());
            private_dir(&snapshot).unwrap();
            persist(
                &backup_receipt(&backups, &snapshot).unwrap(),
                &CommittedBackup {
                    data_dir,
                    device_id: device_id.into(),
                    sequence: 0,
                },
            )
            .unwrap();
            other_nodes.push(snapshot);
        }
        let outside = policy.install_root.join("outside-backups");
        private_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"link target").unwrap();
        let linked = backups.join(uuid::Uuid::new_v4().to_string());
        privatefs::link_dir(&outside, &linked).unwrap();
        persist(
            &backup_receipt(&backups, &linked).unwrap(),
            &CommittedBackup {
                data_dir: data.clone(),
                device_id: journal.device_id.clone(),
                sequence: 0,
            },
        )
        .unwrap();
        journal.previous = journal.candidate.clone();
        journal.candidate = package(&policy.install_root, "1.2.0");
        journal.phase = Phase::Prepared;
        journal.backup = Some(backups.join(uuid::Uuid::new_v4().to_string()));
        persist(&data.join("update-pending.json"), &journal).unwrap();
        let failing = FakeService {
            candidate: journal.candidate.clone(),
            failure: "health",
            starts: std::sync::atomic::AtomicUsize::new(0),
            stops: std::sync::atomic::AtomicUsize::new(0),
        };
        assert!(
            activate(&policy, &data, &failing, &mut journal)
                .await
                .is_err()
        );
        recover_with_service(&policy, &data, &failing, RecoveryMode::ResumeJournal)
            .await
            .unwrap();
        let failed = journal.backup.clone().unwrap();
        journal.candidate = journal.previous.clone();
        journal.phase = Phase::Confirmed;
        persist(&data.join("update-pending.json"), &journal).unwrap();
        recover_with_service(&policy, &data, &service, RecoveryMode::ResumeJournal)
            .await
            .unwrap();
        assert!(!backup_receipt(&backups, &failed).unwrap().exists());
        fs::write(data.join("new-private-snapshot"), b"must be copied whole").unwrap();
        for version in ["1.3.0", "1.4.0", "1.5.0"] {
            journal.previous = installed(&policy.install_root).unwrap();
            journal.candidate = package(&policy.install_root, version);
            journal.phase = Phase::Prepared;
            let current_backup = backups.join(uuid::Uuid::new_v4().to_string());
            journal.backup = Some(current_backup.clone());
            persist(&data.join("update-pending.json"), &journal).unwrap();
            activate(&policy, &data, &service, &mut journal)
                .await
                .unwrap();
            successful.push(current_backup.clone());
            assert_eq!(
                fs::read(current_backup.join("new-private-snapshot")).unwrap(),
                b"must be copied whole"
            );
            assert_eq!(
                successful.iter().filter(|path| path.exists()).count(),
                BACKUP_RETENTION
            );
        }
        let referenced = backups.join(uuid::Uuid::new_v4().to_string());
        backup(&data, &referenced).unwrap();
        persist(
            &backup_receipt(&backups, &referenced).unwrap(),
            &CommittedBackup {
                data_dir: data.clone(),
                device_id: journal.device_id.clone(),
                sequence: 0,
            },
        )
        .unwrap();
        let pending = Journal {
            phase: Phase::Prepared,
            previous: journal.previous.clone(),
            candidate: journal.candidate.clone(),
            device_id: journal.device_id.clone(),
            backup: Some(referenced.clone()),
            resume_service: true,
            force: false,
            state_reset: false,
        };
        persist(&data.join("update-pending.json"), &pending).unwrap();
        assert!(prune_committed_backups(&policy, &data, &journal).is_err());
        assert!(
            referenced.is_dir(),
            "a live journal prevents all pruning for its Node"
        );
        fs::remove_file(data.join("update-pending.json")).unwrap();
        prune_committed_backups(&policy, &data, &journal).unwrap();
        assert!(!referenced.exists());
        assert!(!backup_receipt(&backups, &referenced).unwrap().exists());
        assert!(failed.is_dir() && unknown.is_dir());
        assert!(other_nodes.iter().all(|path| path.is_dir()));
        assert!(privatefs::is_dir_link(&linked).unwrap());
        assert_eq!(fs::read(outside.join("keep")).unwrap(), b"link target");
        let root_alias = policy.install_root.join("root-alias");
        privatefs::link_dir(&policy.install_root, &root_alias).unwrap();
        let linked_policy = Policy {
            install_root: root_alias.clone(),
            channel: policy.channel,
            automatic: policy.automatic,
        };
        assert!(prune_committed_backups(&linked_policy, &data, &journal).is_err());
        privatefs::remove_dir_link(&root_alias).unwrap();
        let moved_backups = policy.install_root.join("kept-backups");
        fs::rename(&backups, &moved_backups).unwrap();
        privatefs::link_dir(&moved_backups, &backups).unwrap();
        assert!(prune_committed_backups(&policy, &data, &journal).is_err());
        privatefs::remove_dir_link(&backups).unwrap();
        fs::rename(&moved_backups, &backups).unwrap();
        fs::remove_dir_all(policy.install_root).unwrap();
    }

    #[test]
    fn committed_release_retention_keeps_referenced_changed_and_unknown_packages() -> Result<()> {
        let root = sandbox();
        let data = root.join("data");
        private_dir(&data)?;
        let legacy = sealed_package(&root, "0.8.0");
        let first = sealed_package(&root, "1.0.0");
        privatefs::link_dir(&first, &root.join("current"))?;
        release::retain_committed(&root, &data, "device", &legacy, &first)?;
        assert!(root.join("releases/.updater-1.0.0.json").is_file());
        assert!(!root.join("releases/.updater-0.8.0.json").exists());
        let second = sealed_package(&root, "1.1.0");
        switch(&root, &second)?;
        release::retain_committed(&root, &data, "device", &first, &second)?;
        let unknown = sealed_package(&root, "0.9.0");
        let staging = root.join("releases/.staging-unclaimed");
        fs::create_dir(&staging)?;
        fs::write(staging.join("keep"), b"unclaimed partial download")?;
        let third = sealed_package(&root, "1.2.0");
        switch(&root, &third)?;
        fs::write(
            data.join("update-pending.json"),
            b"a journal still pins the first package",
        )?;
        assert!(release::retain_committed(&root, &data, "device", &second, &third).is_err());
        assert!(first.is_dir() && second.is_dir());
        fs::remove_file(data.join("update-pending.json"))?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("missing-journal", data.join("update-pending.json"))?;
            assert!(release::retain_committed(&root, &data, "device", &second, &third).is_err());
            fs::remove_file(data.join("update-pending.json"))?;
        }
        release::retain_committed(&root, &data, "device", &second, &third)?;
        assert!(!first.exists());
        assert!(!root.join("releases/.updater-1.0.0.json").exists());
        assert!(legacy.is_dir() && second.is_dir() && third.is_dir());
        assert!(unknown.is_dir() && staging.is_dir());
        fs::write(
            second.join("user-file"),
            b"not part of the committed package",
        )?;
        let outside = root.join("outside");
        private_dir(&outside)?;
        fs::write(outside.join("keep"), b"link target")?;
        privatefs::link_dir(&outside, &first)?;
        fs::copy(
            root.join("releases/.updater-1.2.0.json"),
            root.join("releases/.updater-1.0.0.json"),
        )?;
        let fourth = sealed_package(&root, "1.3.0");
        switch(&root, &fourth)?;
        release::retain_committed(&root, &data, "device", &third, &fourth)?;
        assert_eq!(installed(&root)?, fourth);
        assert_eq!(
            fs::read(second.join("user-file"))?,
            b"not part of the committed package"
        );
        assert!(legacy.is_dir() && third.is_dir());
        assert!(unknown.is_dir() && staging.join("keep").is_file());
        assert!(privatefs::is_dir_link(&first)?);
        assert_eq!(fs::read(outside.join("keep"))?, b"link target");
        let alias = root.join("root-alias");
        privatefs::link_dir(&root, &alias)?;
        assert!(release::retain_committed(&alias, &data, "device", &third, &fourth).is_err());
        privatefs::remove_dir_link(&alias)?;
        privatefs::remove_dir_link(&first)?;
        let releases = root.join("releases");
        let moved = root.join("kept-releases");
        fs::rename(&releases, &moved)?;
        privatefs::link_dir(&moved, &releases)?;
        assert!(release::retain_committed(&root, &data, "device", &third, &fourth).is_err());
        privatefs::remove_dir_link(&releases)?;
        fs::rename(&moved, &releases)?;
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn committed_release_retention_never_adopts_preexisting_user_files() -> Result<()> {
        for contaminated in ["previous", "candidate"] {
            let root = sandbox();
            let data = root.join("data");
            private_dir(&data)?;
            let first = sealed_package(&root, "1.0.0");
            let second = sealed_package(&root, "1.1.0");
            let user_package = if contaminated == "previous" {
                &first
            } else {
                &second
            };
            fs::write(
                user_package.join("user-file"),
                b"predates the first receipt",
            )?;
            privatefs::link_dir(&second, &root.join("current"))?;
            let retained = release::retain_committed(&root, &data, "device", &first, &second);
            assert_eq!(retained.is_ok(), contaminated == "previous");
            assert!(!root.join("releases/.updater-1.0.0.json").exists());
            assert_eq!(
                root.join("releases/.updater-1.1.0.json").is_file(),
                contaminated == "previous"
            );
            let third = sealed_package(&root, "1.2.0");
            let fourth = sealed_package(&root, "1.3.0");
            let fifth = sealed_package(&root, "1.4.0");
            for (previous, candidate) in [(&second, &third), (&third, &fourth), (&fourth, &fifth)] {
                switch(&root, candidate)?;
                release::retain_committed(&root, &data, "device", previous, candidate)?;
                assert_eq!(
                    fs::read(user_package.join("user-file"))?,
                    b"predates the first receipt"
                );
            }
            assert!(!third.exists());
            assert!(!root.join("releases/.updater-1.2.0.json").exists());
            assert!(first.is_dir() && fourth.is_dir() && fifth.is_dir());
            assert_eq!(second.is_dir(), contaminated == "candidate");
            assert!(!root.join("releases/.updater-1.1.0.json").exists());
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[test]
    fn committed_release_retention_never_records_an_unsealed_candidate() -> Result<()> {
        for mutation in ["changed payload", "missing seal"] {
            let root = sandbox();
            let data = root.join("data");
            private_dir(&data)?;
            let first = sealed_package(&root, "1.0.0");
            let second = sealed_package(&root, "1.1.0");
            if mutation == "changed payload" {
                fs::write(second.join("web/index.html"), b"user payload")?;
            } else {
                fs::remove_file(second.join("FILES.sha256"))?;
            }
            privatefs::link_dir(&second, &root.join("current"))?;
            assert!(release::retain_committed(&root, &data, "device", &first, &second).is_err());
            assert!(!root.join("releases/.updater-1.0.0.json").exists());
            assert!(!root.join("releases/.updater-1.1.0.json").exists());
            let third = sealed_package(&root, "1.2.0");
            let fourth = sealed_package(&root, "1.3.0");
            let fifth = sealed_package(&root, "1.4.0");
            for (previous, candidate) in [(&second, &third), (&third, &fourth), (&fourth, &fifth)] {
                switch(&root, candidate)?;
                release::retain_committed(&root, &data, "device", previous, candidate)?;
                assert!(second.is_dir());
                assert!(!root.join("releases/.updater-1.1.0.json").exists());
            }
            if mutation == "changed payload" {
                assert_eq!(fs::read(second.join("web/index.html"))?, b"user payload");
            } else {
                assert!(!second.join("FILES.sha256").exists());
            }
            assert!(!third.exists());
            assert!(fourth.is_dir() && fifth.is_dir());
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[test]
    fn busy_admission_does_not_write_prepared_journal() {
        let (policy, data, journal) = activation_fixture();
        let pending = data.join("update-pending.json");
        fs::remove_file(&pending).unwrap();
        let error = persist_after_admission(&data, &journal, Admission::Busy).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("update deferred; the node could not become idle")
        );
        assert!(!pending.exists());
        assert_eq!(installed(&policy.install_root).unwrap(), journal.previous);
        persist_after_admission(&data, &journal, Admission::Idle).unwrap();
        assert!(pending.exists());
        let stored: Journal = serde_json::from_slice(&fs::read(&pending).unwrap()).unwrap();
        assert_eq!(stored.phase, Phase::Prepared);
        fs::remove_dir_all(policy.install_root).unwrap();
    }

    #[tokio::test]
    async fn running_handoff_starts_once_and_keeps_the_journal_until_acknowledgement() {
        let (policy, data, mut journal) = activation_fixture();
        fs::write(data.join("providers.json"), b"provider-material").unwrap();
        let service = FakeService {
            candidate: journal.candidate.clone(),
            failure: "none",
            starts: std::sync::atomic::AtomicUsize::new(0),
            stops: std::sync::atomic::AtomicUsize::new(0),
        };
        handoff(&policy, &data, &service, &mut journal)
            .await
            .unwrap();
        assert!(data.join("update-pending.json").exists());
        let stored: Journal =
            serde_json::from_slice(&fs::read(data.join("update-pending.json")).unwrap()).unwrap();
        assert_eq!(stored.phase, Phase::Prepared);
        assert_eq!(service.starts.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(service.stops.load(std::sync::atomic::Ordering::SeqCst), 1);
        acknowledge(&policy, &data, &service, &mut journal)
            .await
            .unwrap();
        assert!(!data.join("update-pending.json").exists());
        assert_eq!(service.starts.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(service.stops.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(installed(&policy.install_root).unwrap(), journal.candidate);
        assert_eq!(
            fs::read(data.join("providers.json")).unwrap(),
            b"provider-material"
        );
        fs::remove_dir_all(policy.install_root).unwrap();
    }

    #[tokio::test]
    async fn uncertain_stop_switch_start_and_health_keep_the_journal() {
        for failure in ["stop", "switch", "start", "health"] {
            let (policy, data, mut journal) = activation_fixture();
            fs::write(data.join("providers.json"), b"provider-material").unwrap();
            let update_policy = br#"{"channel":"stable","automatic":false}"#;
            fs::write(data.join("update.json"), update_policy).unwrap();
            if failure == "switch" {
                fs::remove_file(journal.candidate.join("BUILD-INFO.json")).unwrap();
            }
            let service = FakeService {
                candidate: journal.candidate.clone(),
                failure,
                starts: std::sync::atomic::AtomicUsize::new(0),
                stops: std::sync::atomic::AtomicUsize::new(0),
            };
            assert!(
                handoff(&policy, &data, &service, &mut journal)
                    .await
                    .is_err(),
                "{failure}"
            );
            assert!(data.join("update-pending.json").exists(), "{failure}");
            let stored: Journal =
                serde_json::from_slice(&fs::read(data.join("update-pending.json")).unwrap())
                    .unwrap();
            assert_eq!(stored.phase, Phase::Prepared, "{failure}");
            assert_eq!(
                fs::read(data.join("providers.json")).unwrap(),
                b"provider-material",
                "{failure}"
            );
            assert_eq!(
                fs::read(data.join("update.json")).unwrap(),
                update_policy,
                "{failure}"
            );
            if failure == "stop" || failure == "switch" {
                assert_eq!(
                    installed(&policy.install_root).unwrap(),
                    journal.previous,
                    "{failure}"
                );
                assert_eq!(
                    service.starts.load(std::sync::atomic::Ordering::SeqCst),
                    0,
                    "{failure}"
                );
            }
            if failure == "stop" {
                let recovered =
                    recover_with_service(&policy, &data, &service, RecoveryMode::ResumeJournal)
                        .await;
                assert!(
                    recovered.is_err(),
                    "an uncertain stop is not a successful rollback"
                );
                assert!(data.join("update-pending.json").exists());
            }
            fs::remove_dir_all(policy.install_root).unwrap();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn desktop_recovery_refuses_a_dangling_journal_without_clearing_it() {
        let root = sandbox();
        let data = root.join("data");
        private_dir(&data).unwrap();
        let pending = data.join("update-pending.json");
        let missing = root.join("not-a-journal");
        std::os::unix::fs::symlink(&missing, &pending).unwrap();
        let error = recover_desktop_managed(&data, &root).await.unwrap_err();
        assert!(error.to_string().contains("invalid pending update journal"));
        assert!(
            fs::symlink_metadata(&pending)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(!missing.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn stopped_journal_recovery_does_not_start_the_service() {
        let (policy, data, journal) = activation_fixture();
        switch(&policy.install_root, &journal.candidate).unwrap();
        assert!(record_stop_requested(&data, "another-node").is_err());
        record_stop_requested(&data, &journal.device_id).unwrap();
        let service = FakeService {
            candidate: journal.candidate.clone(),
            failure: "none",
            starts: std::sync::atomic::AtomicUsize::new(0),
            stops: std::sync::atomic::AtomicUsize::new(0),
        };
        let held = lock_data_dir(&data).unwrap();
        let pending_before = fs::read(data.join("update-pending.json")).unwrap();
        assert!(
            recover_with_service(&policy, &data, &service, RecoveryMode::ResumeJournal)
                .await
                .is_err()
        );
        assert_eq!(installed(&policy.install_root).unwrap(), journal.candidate);
        assert_eq!(
            fs::read(data.join("update-pending.json")).unwrap(),
            pending_before
        );
        held.unlock().unwrap();
        drop(held);
        recover_with_service(&policy, &data, &service, RecoveryMode::ResumeJournal)
            .await
            .unwrap();
        assert_eq!(service.starts.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(service.stops.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(installed(&policy.install_root).unwrap(), journal.previous);
        assert!(!data.join("update-pending.json").exists());
        assert_eq!(
            fs::read(data.join("identity.json")).unwrap(),
            b"opaque identity fixture"
        );
        fs::remove_dir_all(policy.install_root).unwrap();
    }

    #[tokio::test]
    async fn stopped_release_refuses_before_effects_when_service_does_not_track_current() {
        let (policy, data, journal) = activation_fixture();
        fs::remove_file(data.join("update-pending.json")).unwrap();
        let release = super::DesktopManagedRelease {
            managed_root: &policy.install_root,
            previous: journal.previous.clone(),
            candidate: journal.candidate.clone(),
            device_id: journal.device_id.clone(),
            resume_service: false,
            tracks_current: false,
        };
        let error = super::apply_desktop_managed_release(&data, release, |_| async {
            panic!("a refused stopped update must not switch or start");
        })
        .await
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("stopped node service is not registered to the current program")
        );
        assert!(!data.join("update-pending.json").exists());
        assert_eq!(installed(&policy.install_root).unwrap(), journal.previous);
        assert_eq!(
            fs::read(data.join("node.sqlite3")).unwrap(),
            b"tasks-and-deduplication"
        );
        fs::remove_dir_all(policy.install_root).unwrap();
    }

    #[tokio::test]
    async fn desktop_keep_stopped_recovery_ignores_resume_service() {
        let (policy, data, mut journal) = activation_fixture();
        journal.resume_service = true;
        switch(&policy.install_root, &journal.candidate).unwrap();
        persist(&data.join("update-pending.json"), &journal).unwrap();
        fs::write(data.join("providers.json"), b"provider-material").unwrap();
        fs::write(
            data.join("update.json"),
            br#"{"channel":"stable","automatic":false}"#,
        )
        .unwrap();
        let preserved = [
            data.join("identity.json"),
            data.join("config.json"),
            data.join("node.sqlite3"),
            data.join("node.sqlite3-wal"),
            data.join("providers.json"),
            data.join("update.json"),
        ];
        let before: Vec<_> = preserved
            .iter()
            .map(|path| fs::read(path).unwrap())
            .collect();
        let service = FakeService {
            candidate: journal.candidate.clone(),
            failure: "none",
            starts: std::sync::atomic::AtomicUsize::new(0),
            stops: std::sync::atomic::AtomicUsize::new(0),
        };
        recover_with_service(&policy, &data, &service, RecoveryMode::KeepStopped)
            .await
            .unwrap();
        assert_eq!(service.starts.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(service.stops.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(installed(&policy.install_root).unwrap(), journal.previous);
        assert!(!data.join("update-pending.json").exists());
        for (path, bytes) in preserved.iter().zip(before) {
            if path.exists() {
                assert_eq!(fs::read(path).unwrap(), bytes);
            }
        }
        fs::remove_dir_all(policy.install_root).unwrap();
    }

    #[tokio::test]
    async fn desktop_keep_stopped_recovery_leaves_journal_on_bad_device() {
        let (policy, data, mut journal) = activation_fixture();
        journal.device_id = "other-device".into();
        persist(&data.join("update-pending.json"), &journal).unwrap();
        let service = FakeService {
            candidate: journal.candidate.clone(),
            failure: "none",
            starts: std::sync::atomic::AtomicUsize::new(0),
            stops: std::sync::atomic::AtomicUsize::new(0),
        };
        assert!(
            recover_with_service(&policy, &data, &service, RecoveryMode::KeepStopped)
                .await
                .is_err()
        );
        assert!(data.join("update-pending.json").exists());
        fs::remove_dir_all(policy.install_root).unwrap();
    }

    #[tokio::test]
    async fn failed_stopped_proof_restores_previous_without_starting() {
        let (policy, data, journal) = activation_fixture();
        fs::remove_file(data.join("update-pending.json")).unwrap();
        let release = super::DesktopManagedRelease {
            managed_root: &policy.install_root,
            previous: journal.previous.clone(),
            candidate: journal.candidate.clone(),
            device_id: journal.device_id.clone(),
            resume_service: false,
            tracks_current: true,
        };
        let error = super::apply_desktop_managed_release(&data, release, |_| async {
            Err(anyhow::anyhow!("candidate failed its stopped-state proof"))
        })
        .await
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("candidate failed its stopped-state proof")
        );
        assert!(!data.join("update-pending.json").exists());
        assert_eq!(installed(&policy.install_root).unwrap(), journal.previous);
        fs::remove_dir_all(policy.install_root).unwrap();
    }

    #[test]
    fn reset_state_data_preserves_identity_and_config_while_clearing_state() {
        let root = sandbox();
        let data = root.join("data");
        private_dir(&data).unwrap();
        let outside = root.join("outside-target");
        private_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"must survive").unwrap();

        fs::write(data.join("identity.json"), b"id-bytes").unwrap();
        fs::write(data.join("config.json"), b"cfg-bytes").unwrap();
        // Corrupted data-epoch.json directory is cleaned and replaced by a valid marker file.
        fs::create_dir_all(data.join("data-epoch.json")).unwrap();
        fs::write(data.join("tls-cert.pem"), b"cert").unwrap();
        fs::write(data.join("tls-key.pem"), b"key").unwrap();
        fs::write(data.join("update.json"), b"policy").unwrap();
        fs::write(data.join("update.lock"), b"").unwrap();
        fs::write(data.join("update-pending.json"), b"pending").unwrap();
        fs::write(data.join("node.lock"), b"").unwrap();
        fs::write(data.join("delivery-settings.json"), b"settings").unwrap();
        fs::write(data.join("delivery-wallet.json"), b"wallet").unwrap();
        fs::write(data.join("triage-webhook.key"), b"webhook").unwrap();
        fs::write(data.join("decision-tokens.json"), b"tokens").unwrap();
        fs::create_dir_all(data.join("providers/codex")).unwrap();
        fs::write(data.join("providers/codex/local-login.json"), b"login").unwrap();
        fs::write(data.join("codex-app-server.pid"), b"1234").unwrap();
        fs::write(data.join("cursor-agent.pid"), b"5678").unwrap();
        fs::write(data.join("service.stderr.log"), b"stderr").unwrap();

        fs::write(data.join("node.sqlite3"), b"old-db").unwrap();
        fs::write(data.join("node.sqlite3-wal"), b"old-wal").unwrap();
        fs::write(data.join("node.sqlite3-shm"), b"old-shm").unwrap();
        fs::write(data.join("mesh.sqlite3"), b"old-mesh").unwrap();
        fs::write(data.join("bootstrap.json"), b"stale-bootstrap").unwrap();
        fs::write(data.join("local-access.json"), b"stale-access").unwrap();
        fs::write(data.join("node.log"), b"old-log").unwrap();
        fs::create_dir_all(data.join("blobs/sha256")).unwrap();
        fs::write(data.join("blobs/sha256/blob"), b"bytes").unwrap();
        fs::create_dir_all(data.join("hook-spool")).unwrap();
        fs::write(data.join("hook-spool/legacy.json"), b"hook").unwrap();
        fs::create_dir_all(data.join("delivery/private")).unwrap();
        fs::write(data.join("delivery/service.sqlite3"), b"orders").unwrap();
        privatefs::link_dir(&outside, &data.join("linked-state")).unwrap();

        reset_state_data(&data).unwrap();

        assert_eq!(fs::read(data.join("identity.json")).unwrap(), b"id-bytes");
        assert_eq!(fs::read(data.join("config.json")).unwrap(), b"cfg-bytes");
        assert_eq!(
            fs::read_to_string(data.join("data-epoch.json")).unwrap(),
            format!(r#"{{"data_epoch":{}}}"#, vibeface_control::DATA_EPOCH)
        );
        assert_eq!(fs::read(data.join("tls-cert.pem")).unwrap(), b"cert");
        assert_eq!(fs::read(data.join("tls-key.pem")).unwrap(), b"key");
        assert_eq!(fs::read(data.join("update.json")).unwrap(), b"policy");
        assert!(data.join("update.lock").exists());
        assert!(data.join("update-pending.json").exists());
        assert!(data.join("node.lock").exists());
        assert_eq!(
            fs::read(data.join("delivery-settings.json")).unwrap(),
            b"settings"
        );
        assert_eq!(
            fs::read(data.join("delivery-wallet.json")).unwrap(),
            b"wallet"
        );
        assert_eq!(
            fs::read(data.join("triage-webhook.key")).unwrap(),
            b"webhook"
        );
        assert_eq!(
            fs::read(data.join("decision-tokens.json")).unwrap(),
            b"tokens"
        );
        assert_eq!(
            fs::read(data.join("providers/codex/local-login.json")).unwrap(),
            b"login"
        );
        assert_eq!(
            fs::read(data.join("codex-app-server.pid")).unwrap(),
            b"1234"
        );
        assert_eq!(fs::read(data.join("cursor-agent.pid")).unwrap(), b"5678");
        assert_eq!(
            fs::read(data.join("service.stderr.log")).unwrap(),
            b"stderr"
        );

        // Missing data-epoch.json is also recreated cleanly.
        fs::remove_file(data.join("data-epoch.json")).unwrap();
        reset_state_data(&data).unwrap();
        assert_eq!(
            fs::read_to_string(data.join("data-epoch.json")).unwrap(),
            format!(r#"{{"data_epoch":{}}}"#, vibeface_control::DATA_EPOCH)
        );

        for removed in [
            "node.sqlite3",
            "node.sqlite3-wal",
            "node.sqlite3-shm",
            "mesh.sqlite3",
            "bootstrap.json",
            "local-access.json",
            "node.log",
            "blobs",
            "hook-spool",
            "delivery",
            "linked-state",
        ] {
            assert!(
                fs::symlink_metadata(data.join(removed)).is_err(),
                "{removed} should have been cleared"
            );
        }
        assert_eq!(
            fs::read(outside.join("keep")).unwrap(),
            b"must survive",
            "reset must never traverse symlinks into external directories"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn forced_activation_skips_backup_resets_state_and_commits() {
        let root = sandbox();
        let data = root.join("data");
        private_dir(&data).unwrap();
        fs::write(data.join("identity.json"), b"id-bytes").unwrap();
        fs::write(data.join("config.json"), b"cfg-bytes").unwrap();
        fs::write(data.join("node.sqlite3"), b"incompatible-old-db").unwrap();
        fs::write(data.join("bootstrap.json"), b"stale-bootstrap").unwrap();
        let previous = package(&root, "1.0.0");
        let candidate = package(&root, "1.1.0");
        privatefs::link_dir(&previous, &root.join("current")).unwrap();
        // Existing unrelated backup snapshots are untouched by a forced update.
        let existing_backup = root.join("backups").join(uuid::Uuid::new_v4().to_string());
        private_dir(&root.join("backups")).unwrap();
        private_dir(&existing_backup).unwrap();
        fs::write(existing_backup.join("keep"), b"prior-snapshot").unwrap();
        let policy = Policy {
            install_root: root.clone(),
            channel: Channel::Hourly,
            automatic: false,
        };
        let mut journal = Journal {
            phase: Phase::Prepared,
            previous,
            candidate: candidate.clone(),
            device_id: "device".into(),
            backup: None,
            resume_service: true,
            force: true,
            state_reset: false,
        };
        persist(&data.join("update-pending.json"), &journal).unwrap();
        let service = FakeService {
            candidate: candidate.clone(),
            failure: "none",
            starts: std::sync::atomic::AtomicUsize::new(0),
            stops: std::sync::atomic::AtomicUsize::new(0),
        };

        activate(&policy, &data, &service, &mut journal)
            .await
            .unwrap();

        assert!(journal.state_reset);
        assert_eq!(installed(&root).unwrap(), candidate);
        assert!(!data.join("update-pending.json").exists());
        assert_eq!(
            fs::read_dir(root.join("backups")).unwrap().count(),
            1,
            "forced update must neither create nor delete prior backup snapshots"
        );
        assert_eq!(
            fs::read(existing_backup.join("keep")).unwrap(),
            b"prior-snapshot"
        );
        assert_eq!(fs::read(data.join("identity.json")).unwrap(), b"id-bytes");
        assert_eq!(fs::read(data.join("config.json")).unwrap(), b"cfg-bytes");
        assert!(!data.join("node.sqlite3").exists());
        assert!(!data.join("bootstrap.json").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn forced_activation_failure_and_backup_guards_behave_safely() {
        let root = sandbox();
        let data = root.join("data");
        private_dir(&data).unwrap();
        fs::write(data.join("identity.json"), b"id-bytes").unwrap();
        fs::write(data.join("config.json"), b"cfg-bytes").unwrap();
        fs::write(data.join("node.sqlite3"), b"old-db").unwrap();
        let previous = package(&root, "1.0.0");
        let candidate = package(&root, "1.1.0");
        privatefs::link_dir(&previous, &root.join("current")).unwrap();
        let policy = Policy {
            install_root: root.clone(),
            channel: Channel::Hourly,
            automatic: false,
        };

        // Failure before reset (at stop) keeps state_reset == false and preserves old data.
        let mut stop_journal = Journal {
            phase: Phase::Prepared,
            previous: previous.clone(),
            candidate: candidate.clone(),
            device_id: "device".into(),
            backup: None,
            resume_service: true,
            force: true,
            state_reset: false,
        };
        persist(&data.join("update-pending.json"), &stop_journal).unwrap();
        let stop_failing = FakeService {
            candidate: candidate.clone(),
            failure: "stop",
            starts: std::sync::atomic::AtomicUsize::new(0),
            stops: std::sync::atomic::AtomicUsize::new(0),
        };
        assert!(
            activate(&policy, &data, &stop_failing, &mut stop_journal)
                .await
                .is_err()
        );
        assert!(!stop_journal.state_reset);
        assert_eq!(fs::read(data.join("node.sqlite3")).unwrap(), b"old-db");
        fs::remove_file(data.join("update-pending.json")).unwrap();

        // Failure after reset (at health) sets state_reset == true and clears candidate-written DB
        // during recovery before restarting `previous`.
        let mut journal = Journal {
            phase: Phase::Prepared,
            previous: previous.clone(),
            candidate: candidate.clone(),
            device_id: "device".into(),
            backup: None,
            resume_service: true,
            force: true,
            state_reset: false,
        };
        persist(&data.join("update-pending.json"), &journal).unwrap();
        let failing = FakeService {
            candidate: candidate.clone(),
            failure: "health",
            starts: std::sync::atomic::AtomicUsize::new(0),
            stops: std::sync::atomic::AtomicUsize::new(0),
        };
        assert!(
            activate(&policy, &data, &failing, &mut journal)
                .await
                .is_err()
        );
        assert!(journal.state_reset);
        // Simulate candidate writing a new-schema DB before failing health check.
        fs::write(data.join("node.sqlite3"), b"candidate-new-schema-db").unwrap();
        recover_with_service(&policy, &data, &failing, RecoveryMode::ResumeJournal)
            .await
            .unwrap();
        assert_eq!(installed(&root).unwrap(), previous);
        assert!(!data.join("update-pending.json").exists());
        assert!(!root.join("backups").exists());
        assert!(
            !data.join("node.sqlite3").exists(),
            "rollback of a reset forced update must clear candidate DB before restarting previous"
        );
        assert_eq!(fs::read(data.join("identity.json")).unwrap(), b"id-bytes");

        // Non-forced journal without backup is rejected fail-closed by both handoff and recovery.
        let mut invalid = Journal {
            phase: Phase::Prepared,
            previous: previous.clone(),
            candidate: candidate.clone(),
            device_id: "device".into(),
            backup: None,
            resume_service: true,
            force: false,
            state_reset: false,
        };
        persist(&data.join("update-pending.json"), &invalid).unwrap();
        let ok_service = FakeService {
            candidate,
            failure: "none",
            starts: std::sync::atomic::AtomicUsize::new(0),
            stops: std::sync::atomic::AtomicUsize::new(0),
        };
        assert!(
            handoff(&policy, &data, &ok_service, &mut invalid)
                .await
                .is_err()
        );
        assert!(
            recover_with_service(&policy, &data, &ok_service, RecoveryMode::ResumeJournal)
                .await
                .is_err()
        );
        assert!(validate_journal_package(&root.join("outside"), &root).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn update_apply_force_flag_conflicts_with_automatic() {
        use clap::Parser as _;

        #[derive(clap::Parser)]
        struct Harness {
            #[command(flatten)]
            update: Update,
        }

        let parsed = Harness::try_parse_from(["vibeface", "apply", "--force"]).unwrap();
        assert!(matches!(
            parsed.update.action,
            Action::Apply {
                automatic: false,
                force: true,
                ..
            }
        ));
        assert!(
            Harness::try_parse_from(["vibeface", "apply", "--force", "--automatic"]).is_err(),
            "scheduled automatic updates must never accept --force"
        );
    }
}
