//! CLI stdio MCP server (`vibeface mcp`) and local operator token/approval helpers.
//! Shares the exact 20-tool catalog from `vibeface_control::mcp` with Core HTTP `/mcp`.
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
            let result = match params.get("arguments") {
                None | Some(Value::Null) => match call_tool(profile, name, json!({})).await {
                    Ok(value) => mcp::tool_result_ok(&value),
                    Err(error) => mcp::tool_call_error(&error, format!("{error:#}")),
                },
                Some(value) if value.is_object() => {
                    match call_tool(profile, name, value.clone()).await {
                        Ok(value) => mcp::tool_result_ok(&value),
                        Err(error) => mcp::tool_call_error(&error, format!("{error:#}")),
                    }
                }
                Some(_) => mcp::tool_result_err("tool arguments must be a JSON object"),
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
    if name.starts_with("vibeface_bot_") {
        let (method, validated) = mcp::validate_bot_tool_call(name, args)?;
        let client = profile.client().await?;
        return client.rpc(method, validated).await;
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use vibeface_client::{ClientKey, Endpoint, Entry};

    fn test_profile() -> Profile {
        let dir = std::env::temp_dir().join(format!("vf-cli-mcp-{}", uuid::Uuid::new_v4()));
        let key = ClientKey::create(&dir, "test-passphrase-123456").unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        Profile {
            key: Arc::new(key),
            endpoint: Endpoint::Gateway(Entry {
                origin: "http://127.0.0.1:1".into(),
                node_id: "node-test".into(),
            }),
            directory: dir,
            json: true,
        }
    }

    #[tokio::test]
    async fn stdio_tools_list_exposes_all_20_tools_and_enforces_bot_guards() {
        let profile = test_profile();
        let listed = handle_jsonrpc(
            &profile,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/list"
            }),
        )
        .await
        .unwrap();
        let tools = listed["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 20);
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        for expected in [
            "vibeface_ticket_create",
            "vibeface_ticket_list",
            "vibeface_ticket_get",
            "vibeface_ticket_cancel",
            "vibeface_ticket_logs",
            "vibeface_bot_list",
            "vibeface_bot_create",
            "vibeface_bot_update",
            "vibeface_bot_get",
            "vibeface_bot_send",
            "vibeface_bot_decide",
        ] {
            assert!(names.contains(&expected), "missing tool {expected}");
        }

        // Non-object arguments must be rejected before connecting.
        let non_object = handle_jsonrpc(
            &profile,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "vibeface_bot_list",
                    "arguments": ["bad"]
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(non_object["result"]["isError"], json!(true));

        // Unknown / secret fields must fail schema guard before connecting.
        let secret_arg = handle_jsonrpc(
            &profile,
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "vibeface_bot_create",
                    "arguments": {
                        "call_ref": "ref-1",
                        "name": "Ops",
                        "api_key": "sk-forbidden"
                    }
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(secret_arg["result"]["isError"], json!(true));
        assert!(
            secret_arg["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("unknown field"),
            "expected unknown field error, got {secret_arg}"
        );

        // Dismiss with draft must fail schema guard before connecting.
        let bad_decide = handle_jsonrpc(
            &profile,
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "vibeface_bot_decide",
                    "arguments": {
                        "bot_id": "bot-1",
                        "proposal_id": "prop-1",
                        "call_ref": "ref-2",
                        "decision": "dismiss",
                        "draft": {
                            "title": "T",
                            "prompt": "P",
                            "cwd": "/repo",
                            "agent": "codex"
                        }
                    }
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(bad_decide["result"]["isError"], json!(true));
    }
}
