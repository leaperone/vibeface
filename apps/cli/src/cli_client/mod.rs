pub mod bot;
pub mod chat;
mod identity;
pub mod session;
pub mod ticket;

use crate::{manage::ClientAccess, onboarding};
use anyhow::Result;
use clap::Subcommand;
use serde_json::json;
use session::{Profile, print_value};
use std::path::PathBuf;

#[derive(Subcommand)]
pub enum ClientCommand {
    /// List member Nodes and online state.
    Nodes,
    /// Read settings for the local or target Node.
    NodeSettings {
        #[arg(long)]
        node: Option<String>,
    },
    /// Probe execution providers on the local or target Node.
    ProbeProviders {
        #[arg(long)]
        node: Option<String>,
        #[arg(long)]
        provider: Option<String>,
    },
    /// List pending join requests visible to this client.
    PendingJoins,
    /// Inspect, resume or explicitly discard the saved identity operation.
    IdentityPlan(identity::IdentityOptions),
    /// Save the selected Gateway and target for this client identity.
    RememberEntry,
    /// Replace the recovery file and password while keeping all current members.
    RotateRecovery {
        #[arg(long)]
        recovery_file: PathBuf,
        #[arg(long)]
        new_recovery_file: PathBuf,
        #[arg(long)]
        recovery_password_fd: Option<i64>,
        #[arg(long)]
        new_recovery_password_fd: Option<i64>,
    },
}

pub async fn run(access: &ClientAccess, command: ClientCommand) -> Result<()> {
    if let ClientCommand::IdentityPlan(options) = command {
        return identity::run(access, options).await;
    }
    let profile = Profile::open(access)?;
    match command {
        ClientCommand::Nodes => {
            let client = profile.client().await?;
            let nodes = client.nodes().await?;
            print_value(&json!({ "nodes": nodes }), access.json)
        }
        ClientCommand::NodeSettings { node } => {
            let client = profile.client().await?;
            let value = client.node_settings(node.as_deref()).await?;
            print_value(&value, access.json)
        }
        ClientCommand::ProbeProviders { node, provider } => {
            let client = profile.client().await?;
            let value = client
                .probe_providers(node.as_deref(), provider.as_deref())
                .await?;
            print_value(&value, access.json)
        }
        ClientCommand::PendingJoins => {
            let client = profile.client().await?;
            let value = onboarding::sanitize_pending_joins(client.pending_joins().await?);
            print_value(&value, access.json)
        }
        ClientCommand::RememberEntry => {
            let entry = match &profile.endpoint {
                vibeface_client::Endpoint::Gateway(entry) => entry.clone(),
                vibeface_client::Endpoint::Preferred { gateway, .. } => gateway.clone(),
                _ => anyhow::bail!("remember-entry requires a gateway endpoint"),
            };
            let mut key = access.unlock()?;
            let network_id = key
                .network_id()
                .map(str::to_owned)
                .ok_or_else(|| anyhow::anyhow!("client key is not joined to a network yet"))?;
            key.remember(&network_id, entry.clone())?;
            print_value(
                &json!({ "remembered": entry.origin, "node_id": entry.node_id }),
                access.json,
            )
        }
        ClientCommand::RotateRecovery { .. } => {
            anyhow::bail!("use vibeface client identity-plan for recovery rotation")
        }
        ClientCommand::IdentityPlan(_) => unreachable!(),
    }
}
