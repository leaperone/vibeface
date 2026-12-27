//! Stateless `vibeface chat` forwarding to a target Node (`node_chat`), writing zero DB rows.
use crate::{cli_client::session::Profile, manage::ClientAccess};
use anyhow::Result;
use clap::Args;
use vibeface_client::{ChatMessage, NodeChatRequest};

#[derive(Args)]
pub struct ChatOptions {
    #[command(flatten)]
    pub client: ClientAccess,
    /// Prompt text to send to the Node agent.
    #[arg(long)]
    pub message: String,
    /// Target Node device ID (defaults to the connected Node).
    #[arg(long)]
    pub target_node: Option<String>,
    #[arg(long)]
    pub agent: Option<String>,
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long)]
    pub cwd: Option<String>,
    #[arg(long)]
    pub system: Option<String>,
    /// Include recent ticket summaries as read-only context.
    #[arg(long)]
    pub include_recent_tickets: bool,
}

pub async fn run(options: ChatOptions) -> Result<()> {
    let profile = Profile::open(&options.client)?;
    let client = profile.client().await?;
    let reply = client
        .node_chat(NodeChatRequest {
            target_node: options.target_node,
            agent: options.agent,
            model: options.model,
            cwd: options.cwd,
            system_prompt: options.system,
            include_recent_tickets: options.include_recent_tickets,
            messages: vec![ChatMessage {
                role: "user".into(),
                content: options.message,
            }],
        })
        .await?;
    if profile.json {
        profile.print(&reply)
    } else {
        println!("{}", reply.text);
        Ok(())
    }
}
