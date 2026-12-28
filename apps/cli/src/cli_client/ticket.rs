//! CLI commands for linear tickets (`vibeface ticket <create|list|get|cancel|logs>`).
use crate::{cli_client::session::Profile, manage::ClientAccess};
use anyhow::{Context as _, Result};
use clap::{Args, Subcommand};
use serde_json::json;
use vibeface_client::{TicketCreateRequest, TicketState};

#[derive(Args)]
pub struct TicketOptions {
    #[command(flatten)]
    pub client: ClientAccess,
    #[command(subcommand)]
    pub command: TicketCommand,
}

#[derive(Subcommand)]
pub enum TicketCommand {
    /// Create and dispatch a linear ticket on a target Node.
    Create {
        #[arg(long)]
        title: String,
        #[arg(long)]
        prompt: String,
        #[arg(long)]
        cwd: String,
        /// Target Node device ID (defaults to the connected Node).
        #[arg(long)]
        target_node: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        #[arg(long)]
        call_ref: Option<String>,
    },
    /// List linear tickets.
    List {
        #[arg(long)]
        state: Option<String>,
        /// Only list tickets on this Node.
        #[arg(long)]
        target_node: Option<String>,
        /// Check the original submission on its target, even if it has not synced yet.
        #[arg(long, requires = "target_node", conflicts_with = "state")]
        call_ref: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Fetch full details of one linear ticket.
    Get { ticket_id: String },
    /// Cancel a running ticket.
    Cancel {
        ticket_id: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Read redacted execution logs from the executing Node on demand.
    Logs {
        ticket_id: String,
        #[arg(long)]
        offset: Option<u64>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        tail: bool,
    },
}

pub async fn run(options: TicketOptions) -> Result<()> {
    let profile = Profile::open(&options.client)?;
    let client = profile.client().await?;
    match options.command {
        TicketCommand::Create {
            title,
            prompt,
            cwd,
            target_node,
            agent,
            model,
            effort,
            call_ref,
        } => {
            let call_ref = call_ref.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            vibeface_protocol::validate_id(&call_ref).map_err(anyhow::Error::msg)?;
            let target = target_node
                .as_deref()
                .unwrap_or_else(|| profile.endpoint.node_id())
                .to_owned();
            anyhow::ensure!(
                target.len() == 64 && target.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid target Node device ID"
            );
            let detail = client
                .ticket_create(TicketCreateRequest {
                    title,
                    prompt,
                    cwd,
                    target_node,
                    agent,
                    model,
                    effort,
                    isolation: None,
                    call_ref: Some(call_ref.clone()),
                })
                .await
                .with_context(|| crate::onboarding::WriteRequest {
                    method: "ticket_create",
                    call_ref,
                    target_node: target,
                })?;
            profile.print(&detail)
        }
        TicketCommand::List {
            state,
            target_node,
            call_ref,
            limit,
        } => {
            if let Some(reference) = call_ref {
                let target = target_node
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("missing target"))?;
                let receipt = client.ticket_receipt(target, &reference).await?;
                return profile
                    .print(&json!({ "tickets": receipt.into_iter().collect::<Vec<_>>() }));
            }
            let parsed_state = state
                .as_deref()
                .map(|s| s.parse::<TicketState>())
                .transpose()
                .map_err(|_| anyhow::anyhow!("invalid ticket state"))?;
            let tickets = client
                .ticket_list(parsed_state, target_node.as_deref(), Some(limit))
                .await?;
            profile.print(&json!({ "tickets": tickets }))
        }
        TicketCommand::Get { ticket_id } => {
            let detail = client.ticket_get(&ticket_id).await?;
            profile.print(&detail)
        }
        TicketCommand::Cancel { ticket_id, reason } => {
            let detail = client.ticket_cancel(&ticket_id, reason.as_deref()).await?;
            profile.print(&detail)
        }
        TicketCommand::Logs {
            ticket_id,
            offset,
            limit,
            tail,
        } => {
            let logs = client.ticket_logs(&ticket_id, offset, limit, tail).await?;
            profile.print(&logs)
        }
    }
}
