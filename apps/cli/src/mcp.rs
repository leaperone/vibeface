//! CLI stdio MCP server (`vibeface mcp`) and local operator token/approval helpers.
use crate::{
    cli_client::session::{Profile, require_accepted},
    manage::{self, ClientAccess},
};
use anyhow::{Context as _, Result, ensure};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::{io::Write as _, path::PathBuf};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
use vibeface_bridge::platform::privatefs;
use vibeface_client::{
    Action, LogFilter, ReadRequest,
    history::{HistoryRequest, HistorySection},
    wire::{InputIntent, InputRequest, InputRoute, InputTarget, WorkspaceCommand},
};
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
                            "label": result["label"],
                            "created_ms": result["created_ms"],
                            "secret_output": path,
                            "secret_saved": true,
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
    match name {
        "vibeface_nodes" => profile.read(ReadRequest::Nodes).await,
        "vibeface_list_bots" => profile.read(ReadRequest::Home).await,
        "vibeface_workspace_state" => profile.read(ReadRequest::Workspace).await,
        "vibeface_open_works" => profile.read(ReadRequest::OpenWorks).await,
        "vibeface_work_status" => {
            profile
                .read(ReadRequest::Work {
                    conversation_id: required_str(&args, "conversation_id")?,
                    work_id: required_str(&args, "work_id")?,
                })
                .await
        }
        "vibeface_conversation_history" => {
            let section: HistorySection = serde_json::from_value(args["section"].clone())
                .context("invalid conversation history section")?;
            let req = HistoryRequest {
                conversation_id: required_str(&args, "conversation_id")?,
                section,
                cursor: opt_str(&args, "cursor"),
                limit: args["limit"].as_u64().map(|v| v as usize).unwrap_or(50),
            };
            profile.read(ReadRequest::ConversationHistory(req)).await
        }
        "vibeface_questions" => profile.read(ReadRequest::Questions).await,
        "vibeface_read_logs" => {
            let level = match args.get("level") {
                Some(v) if !v.is_null() => Some(serde_json::from_value(v.clone())?),
                _ => None,
            };
            let sources = match args.get("sources") {
                Some(v) if !v.is_null() => serde_json::from_value(v.clone())?,
                _ => Vec::new(),
            };
            let filter = LogFilter {
                since_ms: args["since_ms"].as_i64(),
                until_ms: args["until_ms"].as_i64(),
                level,
                sources,
                conversation_id: opt_str(&args, "conversation_id"),
                work_id: opt_str(&args, "work_id"),
                text: opt_str(&args, "contains").or_else(|| opt_str(&args, "text")),
                limit: args["limit"].as_u64().map(|v| v as usize),
            };
            profile.read(ReadRequest::LogsFiltered(filter)).await
        }
        "vibeface_send_input" => {
            let conversation_id = required_str(&args, "conversation_id")?;
            let text = required_str(&args, "text")?;
            let message_id = opt_str(&args, "message_id")
                .unwrap_or_else(|| format!("mcp-{}", uuid::Uuid::new_v4().simple()));
            let target: InputTarget = match args.get("target") {
                Some(v) if !v.is_null() => serde_json::from_value(v.clone())?,
                _ => {
                    let home = profile.read(ReadRequest::Home).await?;
                    let bot_id = home["bots"]
                        .as_array()
                        .and_then(|bots| {
                            bots.iter()
                                .find(|b| b["conversation_id"] == conversation_id)
                                .and_then(|b| b["bot_id"].as_str())
                        })
                        .context("bot not found for conversation_id; pass explicit target")?
                        .to_owned();
                    InputTarget::BotMain { bot_id }
                }
            };
            let input = InputRequest {
                message_id,
                route: InputRoute {
                    target,
                    intent: InputIntent::Continue,
                    expected_revision: None,
                    sequence: 0,
                },
                text,
                attachments: Vec::new(),
                report_results: true,
                quotes: None,
            };
            let op = profile
                .submit(Action::Input {
                    conversation_id,
                    input,
                })
                .await?;
            require_accepted(&op)?;
            Ok(serde_json::to_value(op)?)
        }
        "vibeface_workspace_command" => {
            let command: WorkspaceCommand =
                serde_json::from_value(args["command"].clone()).context("invalid command")?;
            let op = profile.submit(Action::Workspace { command }).await?;
            require_accepted(&op)?;
            Ok(serde_json::to_value(op)?)
        }
        "vibeface_answer_question" => {
            let question_id = required_str(&args, "question_id")?;
            let text = required_str(&args, "text")?;
            let conversation_id = match opt_str(&args, "conversation_id") {
                Some(c) => c,
                None => {
                    let questions = profile.read(ReadRequest::Questions).await?;
                    questions["questions"]
                        .as_array()
                        .and_then(|list| {
                            list.iter()
                                .find(|q| q["question_id"] == question_id)
                                .and_then(|q| q["conversation_id"].as_str())
                        })
                        .context("question not found; pass conversation_id")?
                        .to_owned()
                }
            };
            let op = profile
                .submit(Action::Answer {
                    conversation_id,
                    question_id,
                    text,
                })
                .await?;
            require_accepted(&op)?;
            Ok(serde_json::to_value(op)?)
        }
        "vibeface_stop_reply" => {
            let op = profile
                .submit(Action::StopReply {
                    conversation_id: required_str(&args, "conversation_id")?,
                    trigger: required_str(&args, "trigger")?,
                })
                .await?;
            require_accepted(&op)?;
            Ok(serde_json::to_value(op)?)
        }
        "vibeface_dispatch_work" => {
            let agent = match args.get("agent") {
                Some(v) if !v.is_null() => Some(serde_json::from_value(v.clone())?),
                _ => None,
            };
            let op = profile
                .submit(Action::DispatchWork {
                    conversation_id: required_str(&args, "conversation_id")?,
                    call_ref: required_str(&args, "call_ref")?,
                    title: required_str(&args, "title")?,
                    prompt: required_str(&args, "prompt")?,
                    target_node: opt_str(&args, "target_node"),
                    agent,
                    cwd: opt_str(&args, "cwd"),
                    model: opt_str(&args, "model"),
                    effort: opt_str(&args, "effort"),
                    continues: opt_str(&args, "continues"),
                    thread: opt_str(&args, "thread"),
                    isolation: opt_str(&args, "isolation"),
                })
                .await?;
            require_accepted(&op)?;
            Ok(serde_json::to_value(op)?)
        }
        "vibeface_stop_work" => {
            let op = profile
                .submit(Action::StopWork {
                    conversation_id: required_str(&args, "conversation_id")?,
                    work_id: required_str(&args, "work_id")?,
                })
                .await?;
            require_accepted(&op)?;
            Ok(serde_json::to_value(op)?)
        }
        "vibeface_create_invite" => {
            let mut session = profile.key.connect_endpoint(&profile.endpoint).await?;
            let link = session.invite().await?;
            Ok(json!({
                "link": link,
                "single_use": true,
                "expires_in_seconds": 600,
            }))
        }
        "vibeface_join_requests" => {
            let mut session = profile.key.connect_endpoint(&profile.endpoint).await?;
            let requests: Vec<Value> = session
                .requests()
                .await?
                .into_iter()
                .map(strip_join_secrets)
                .collect();
            Ok(json!({ "requests": requests }))
        }
        _ => anyhow::bail!("unknown tool: {name}"),
    }
}

fn strip_join_secrets(mut request: Value) -> Value {
    if let Some(obj) = request.as_object_mut() {
        for sensitive in ["commit", "admin_nonce", "joiner_nonce", "code"] {
            obj.remove(sensitive);
        }
    }
    request
}

fn required_str(args: &Value, key: &str) -> Result<String> {
    let value = args[key]
        .as_str()
        .with_context(|| format!("{key} is required"))?;
    ensure!(!value.trim().is_empty(), "{key} must not be empty");
    Ok(value.to_owned())
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args[key].as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_catalog_parity_matches_shared_control_definitions() {
        let listed = mcp::tools_list_value();
        let names: Vec<&str> = listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names.len(), 16);
        assert!(names.contains(&"vibeface_dispatch_work"));
        assert!(names.contains(&"vibeface_nodes"));
        assert!(names.contains(&"vibeface_create_invite"));
        assert!(names.contains(&"vibeface_join_requests"));
    }

    #[test]
    fn strip_join_secrets_removes_sas_and_commit_fields() {
        let cleaned = strip_join_secrets(json!({
            "join_id": "abc",
            "status": "confirming",
            "commit": "secret-commit",
            "admin_nonce": "n1",
            "joiner_nonce": "n2",
            "code": "123456",
            "name": "t3os-1",
        }));
        assert_eq!(cleaned["join_id"], "abc");
        assert_eq!(cleaned["name"], "t3os-1");
        for sensitive in ["commit", "admin_nonce", "joiner_nonce", "code"] {
            assert!(
                cleaned.get(sensitive).is_none(),
                "{sensitive} must be stripped"
            );
        }
    }
}
