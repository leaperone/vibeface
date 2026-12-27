//! CLI commands for linear tickets (`vibeface ticket <create|list|get|cancel|logs>`).
use crate::{cli_client::session::Profile, manage::ClientAccess};
use anyhow::Result;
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
        isolation: Option<String>,
        #[arg(long)]
        call_ref: Option<String>,
    },
    /// List linear tickets.
    List {
        #[arg(long)]
        state: Option<String>,
        /// Target Node device ID (defaults to the connected Node).
        #[arg(long)]
        target_node: Option<String>,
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
            isolation,
            call_ref,
        } => {
            let detail = client
                .ticket_create(TicketCreateRequest {
                    title,
                    prompt,
                    cwd,
                    target_node,
                    agent,
                    model,
                    effort,
                    isolation,
                    call_ref,
                })
                .await?;
            profile.print(&detail)
        }
        TicketCommand::List {
            state,
            target_node,
            limit,
        } => {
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
