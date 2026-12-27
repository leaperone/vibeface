//! CLI stdio MCP server (`vibeface mcp`) and local operator token/approval helpers.
//! Shares the exact 14-tool catalog from `vibeface_control::mcp` with Core HTTP `/mcp`.
use crate::{
    cli_client::session::Profile,
    manage::{self, ClientAccess},
};
use anyhow::{Context as _, Result, ensure};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::{io::Write as _, path::PathBuf};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
use vibeface_bridge::platform::privatefs;
use vibeface_control::mcp;

#[derive(Args)]
pub struct McpOptions {
    #[command(flatten)]
    pub client: ClientAccess,
    #[command(subcommand)]
    pub command: Option<McpCommand>,
}

#[derive(Subcommand)]
pub enum McpCommand {
    /// Run the stdio JSON-RPC 2.0 MCP server (default).
    Serve,
    /// Mint a 5-minute single-use operator approval code for OAuth consent.
    ApproveCode,
    /// Manage MCP Bearer tokens via the local Node operator socket.
    Token {
        #[command(subcommand)]
        action: McpTokenAction,
    },
}

#[derive(Subcommand)]
pub enum McpTokenAction {
    /// List MCP Bearer tokens (metadata only).
    List,
    /// Create a new MCP Bearer token.
    Create {
        #[arg(long)]
        label: String,
        /// Write the created token JSON privately to this file.
        #[arg(long)]
        secret_output: Option<PathBuf>,
        /// Explicitly print the token secret to stdout instead of requiring --secret-output.
        #[arg(long)]
        stdout: bool,
    },
    /// Revoke an MCP Bearer token by ID.
    Revoke { token_id: String },
}

pub async fn run(options: McpOptions) -> Result<()> {
    match options.command.unwrap_or(McpCommand::Serve) {
        McpCommand::Serve => serve_stdio(&options.client).await,
        McpCommand::ApproveCode => {
            let result = manage::operator(
                &options.client.data_dir,
                "create_mcp_approval_code",
                json!({}),
            )
            .await?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
        McpCommand::Token { action } => match action {
            McpTokenAction::List => {
                let result =
                    manage::operator(&options.client.data_dir, "mcp_tokens", json!({})).await?;
                println!("{}", serde_json::to_string_pretty(&result)?);
                Ok(())
            }
            McpTokenAction::Create {
                label,
                secret_output,
                stdout,
            } => {
                ensure!(
                    secret_output.is_some() || stdout,
                    "creating an MCP token requires --secret-output FILE or explicit --stdout"
                );
                let result = manage::operator(
                    &options.client.data_dir,
                    "create_mcp_token",
                    json!({ "label": label }),
                )
                .await?;
                if let Some(path) = secret_output {
                    let mut file = privatefs::create_new(&path)
                        .context("cannot create private token output file")?;
                    serde_json::to_writer(&mut file, &result)?;
                    writeln!(file)?;
                    file.sync_all()?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "token_id": result["token_id"],
                            "label": label,
                            "secret_output": path,
                            "secret_saved": true
                        }))?
                    );
                } else {
                    println!("{}", serde_json::to_string_pretty(&result)?);
                }
                Ok(())
            }
            McpTokenAction::Revoke { token_id } => {
                let result = manage::operator(
                    &options.client.data_dir,
                    "revoke_mcp_token",
                    json!({ "token_id": token_id }),
                )
                .await?;
                println!("{}", serde_json::to_string_pretty(&result)?);
                Ok(())
            }
        },
    }
}

async fn serve_stdio(access: &ClientAccess) -> Result<()> {
    let profile = Profile::open_non_interactive(access)?;
    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(error) => {
                let mut frame = serde_json::to_vec(&json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {error}") }
                }))?;
                frame.push(b'\n');
                stdout.write_all(&frame).await?;
                stdout.flush().await?;
                continue;
            }
        };
        if let Some(response) = handle_jsonrpc(&profile, request).await {
            let mut frame = serde_json::to_vec(&response)?;
            frame.push(b'\n');
            stdout.write_all(&frame).await?;
            stdout.flush().await?;
        }
    }
    Ok(())
}

pub async fn handle_jsonrpc(profile: &Profile, request: Value) -> Option<Value> {
    let Some(obj) = request.as_object() else {
        return Some(json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": { "code": -32600, "message": "Invalid Request" }
        }));
    };
    let jsonrpc_ok = obj.get("jsonrpc").and_then(Value::as_str) == Some("2.0");
    let method = obj.get("method").and_then(Value::as_str);
    let raw_id = obj.get("id");
    let valid_id = raw_id.is_none_or(|id| id.is_string() || id.is_number());
    if !jsonrpc_ok || method.is_none() || !valid_id {
        let reply_id = raw_id
            .filter(|id| id.is_string() || id.is_number())
            .cloned()
            .unwrap_or(Value::Null);
        return Some(json!({
            "jsonrpc": "2.0",
            "id": reply_id,
            "error": { "code": -32600, "message": "Invalid Request" }
        }));
    }
    let method = method.unwrap_or_default();
    if method.starts_with("notifications/") || raw_id.is_none() {
        return None;
    }
    let id = raw_id.cloned().unwrap_or(Value::Null);
    let params = &request["params"];
    let response = match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": mcp::PROTOCOL_VERSION,
                "capabilities": {
                    "tools": { "listChanged": false }
                },
                "serverInfo": {
                    "name": "vibeface",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }
        }),
        "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": mcp::tools_list_value(),
        }),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or_default();
            let args = if params["arguments"].is_object() {
                params["arguments"].clone()
            } else {
                json!({})
            };
            let result = match call_tool(profile, name, args).await {
                Ok(value) => mcp::tool_result_ok(&value),
                Err(error) => mcp::tool_result_err(format!("{error:#}")),
            };
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result,
            })
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: {method}") }
        }),
    };
    Some(response)
}

async fn call_tool(profile: &Profile, name: &str, args: Value) -> Result<Value> {
    let client = profile.client().await?;
    match name {
        "vibeface_nodes" => client.rpc("nodes", json!({})).await,
        "vibeface_node_settings" => client.rpc("node_settings", args).await,
        "vibeface_configure_node" => client.rpc("configure_node", args).await,
        "vibeface_configure_provider" => client.rpc("configure_provider", args).await,
        "vibeface_probe_providers" => client.rpc("probe_providers", args).await,
        "vibeface_ticket_create" => client.rpc("ticket_create", args).await,
        "vibeface_ticket_list" => client.rpc("ticket_list", args).await,
        "vibeface_ticket_get" => client.rpc("ticket_get", args).await,
        "vibeface_ticket_cancel" => client.rpc("ticket_cancel", args).await,
        "vibeface_ticket_logs" => client.rpc("ticket_logs", args).await,
        "vibeface_node_chat" => client.rpc("node_chat", args).await,
        "vibeface_read_logs" => {
            let mut query = args.clone();
            if let Some(obj) = query.as_object_mut()
                && obj.get("text").is_none()
                && let Some(needle) = obj.remove("contains").or_else(|| obj.remove("grep"))
            {
                obj.insert("text".into(), needle);
            }
            client.logs(query).await
        }
        "vibeface_create_invite" => client.node_invite().await,
        "vibeface_join_requests" => client.pending_joins().await,
        _ => anyhow::bail!("unknown MCP tool '{name}'"),
    }
}
