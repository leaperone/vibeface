//! One-shot CLI runner for tickets and stateless `node_chat`.
//!
//! Spawns a single managed subprocess per ticket or chat turn:
//! - `codex`: `codex exec --json --skip-git-repo-check -C <cwd> ... -`
//! - `antigravity`: `agy acp --dangerously-skip-permissions` (single stdio JSON-RPC turn)
//! - `claude`: `claude -p --output-format stream-json --verbose --dangerously-skip-permissions`
//!
//! Output chunks are redacted and streamed ONLY to the local ticket log file (never synced).
//! Stateless chat passes `log_ctx = None` and writes zero bytes to disk or SQLite.
use crate::{model::*, providers::Provider, store::tickets::append_ticket_log_line};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::watch,
};
use vibeface_bridge::platform::tree::Tree;

const MAX_OUTPUT_BYTES: usize = MAX_TICKET_RESULT_BYTES;
const DEFAULT_CHAT_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_TICKET_TIMEOUT: Duration = Duration::from_secs(3600);

#[derive(Clone)]
pub struct TicketLogContext {
    pub data_dir: PathBuf,
    pub ticket_id: String,
    pub secrets: Vec<String>,
}

impl TicketLogContext {
    fn log(&self, stream: &str, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        let _ =
            append_ticket_log_line(&self.data_dir, &self.ticket_id, stream, text, &self.secrets);
    }
}

pub struct RunnerRequest {
    pub provider: Provider,
    pub bin: PathBuf,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub prompt: String,
    pub log_ctx: Option<TicketLogContext>,
    pub cancel: watch::Receiver<bool>,
    pub is_chat: bool,
}

pub struct RunnerResult {
    pub text: String,
    pub cancelled: bool,
    pub error: Option<String>,
    pub failure_kind: Option<FailureKind>,
}

pub async fn run_provider_oneshot(req: RunnerRequest) -> Result<RunnerResult> {
    ensure!(
        req.cwd.is_dir(),
        "cwd is not a directory: {}",
        req.cwd.display()
    );
    let timeout = if req.is_chat {
        DEFAULT_CHAT_TIMEOUT
    } else {
        DEFAULT_TICKET_TIMEOUT
    };
    let res = match req.provider {
        Provider::Codex => tokio::time::timeout(timeout, run_codex(req)).await,
        Provider::Antigravity => tokio::time::timeout(timeout, run_antigravity(req)).await,
        Provider::Claude => tokio::time::timeout(timeout, run_claude(req)).await,
        other => bail!(
            "provider '{}' is not yet supported by the one-shot runner (supported: codex, antigravity, claude)",
            other.name()
        ),
    };
    match res {
        Ok(res) => res,
        Err(_) => Ok(RunnerResult {
            text: String::new(),
            cancelled: false,
            error: Some("execution timed out".into()),
            failure_kind: Some(FailureKind::TimedOut),
        }),
    }
}

fn prepare_std_command(
    bin: &Path,
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> std::process::Command {
    let mut cmd = std::process::Command::new(bin);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("VIBEFACE_") {
            cmd.env_remove(name);
        }
    }
    cmd.current_dir(cwd)
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

struct KillTreeOnDrop(Tree);

impl KillTreeOnDrop {
    fn kill(&mut self) {
        self.0.kill();
    }
}

impl Drop for KillTreeOnDrop {
    fn drop(&mut self) {
        self.0.kill();
    }
}

fn spawn_tree(
    cmd: std::process::Command,
    label: &str,
) -> Result<(KillTreeOnDrop, tokio::process::Child)> {
    let key = format!("vf-ticket-{label}-{}", uuid::Uuid::new_v4());
    let (tree, child) = Tree::spawn(cmd, &key, true)?;
    Ok((KillTreeOnDrop(tree), child))
}

fn push_bounded(target: &mut String, chunk: &str) {
    if target.len() >= MAX_OUTPUT_BYTES {
        return;
    }
    let remain = MAX_OUTPUT_BYTES - target.len();
    if chunk.len() <= remain {
        target.push_str(chunk);
    } else {
        let mut end = remain;
        while !chunk.is_char_boundary(end) {
            end -= 1;
        }
        target.push_str(&chunk[..end]);
    }
}

fn redact_output(text: &str, secrets: &[String]) -> String {
    let mut s = crate::logging::redact(text, secrets);
    let mut v = json!(s);
    crate::logging::blank_credentials_in(&mut v);
    if let Some(clean) = v.as_str() {
        s = clean.to_owned();
    }
    s
}

async fn run_codex(req: RunnerRequest) -> Result<RunnerResult> {
    let secrets: Vec<String> = req.env.values().cloned().collect();
    let mut cmd = prepare_std_command(&req.bin, &req.cwd, &req.env);
    cmd.args(["exec", "--json", "--skip-git-repo-check", "-C"])
        .arg(&req.cwd);
    if let Some(model) = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        cmd.args(["-m", model]);
    }
    if let Some(effort) = req
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        cmd.args(["-c", &format!("model_reasoning_effort={effort}")]);
    }
    cmd.args(["--dangerously-bypass-approvals-and-sandbox", "-"]);

    let (mut tree, mut child) = spawn_tree(cmd, "codex")
        .with_context(|| format!("failed to spawn codex at {}", req.bin.display()))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(req.prompt.as_bytes()).await?;
        let _ = stdin.shutdown().await;
    }
    let stdout = child.stdout.take().context("missing codex stdout")?;
    let stderr = child.stderr.take().context("missing codex stderr")?;
    let log_err = req.log_ctx.clone();
    let err_secrets = secrets.clone();
    let stderr_task = tokio::spawn(async move {
        let mut reader = BufReader::new(stderr).lines();
        let mut tail = String::new();
        while let Ok(Some(line)) = reader.next_line().await {
            if let Some(ctx) = &log_err {
                ctx.log("stderr", &line);
            }
            if tail.len() < 4096 {
                tail.push_str(&line);
                tail.push('\n');
            }
        }
        redact_output(&tail, &err_secrets)
    });

    let mut lines = BufReader::new(stdout).lines();
    let mut cancel = req.cancel;
    let mut final_text = String::new();
    let mut error_msg: Option<String> = None;
    let mut failed = false;
    let mut cancelled = false;

    loop {
        tokio::select! {
            changed = cancel.changed() => {
                if changed.is_ok() && *cancel.borrow() {
                    cancelled = true;
                    tree.kill();
                    let _ = child.kill().await;
                    break;
                }
            }
            line = lines.next_line() => {
                let Ok(Some(line)) = line else {
                    break;
                };
                if let Some(ctx) = &req.log_ctx {
                    ctx.log("stdout", &line);
                }
                if let Ok(event) = serde_json::from_str::<Value>(line.trim()) {
                    let kind = event["type"].as_str().unwrap_or_default();
                    if kind == "item.completed" {
                        let item = &event["item"];
                        if item["type"].as_str() == Some("agent_message")
                            && let Some(text) = item["text"].as_str()
                        {
                            final_text.clear();
                            push_bounded(&mut final_text, text);
                        }
                    } else if kind == "error" || kind == "turn.failed" {
                        failed = true;
                        if let Some(msg) = event["message"]
                            .as_str()
                            .or_else(|| event["error"]["message"].as_str())
                        {
                            error_msg = Some(redact_output(msg, &secrets));
                        }
                    }
                }
            }
        }
    }

    let status = child.wait().await?;
    let stderr_tail = stderr_task.await.unwrap_or_default();
    let text = redact_output(&final_text, &secrets);
    if cancelled {
        return Ok(RunnerResult {
            text,
            cancelled: true,
            error: Some("ticket cancelled".into()),
            failure_kind: Some(FailureKind::Lost),
        });
    }
    if failed || !status.success() {
        let msg = error_msg.unwrap_or_else(|| {
            if !stderr_tail.trim().is_empty() {
                stderr_tail.trim().to_owned()
            } else {
                format!("codex exited with {status}")
            }
        });
        return Ok(RunnerResult {
            text,
            cancelled: false,
            error: Some(msg),
            failure_kind: Some(FailureKind::Unknown),
        });
    }
    Ok(RunnerResult {
        text,
        cancelled: false,
        error: None,
        failure_kind: None,
    })
}

async fn run_claude(req: RunnerRequest) -> Result<RunnerResult> {
    let secrets: Vec<String> = req.env.values().cloned().collect();
    let mut cmd = prepare_std_command(&req.bin, &req.cwd, &req.env);
    cmd.args([
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--dangerously-skip-permissions",
    ]);
    if let Some(model) = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        cmd.args(["--model", model]);
    }
    let (mut tree, mut child) = spawn_tree(cmd, "claude")
        .with_context(|| format!("failed to spawn claude at {}", req.bin.display()))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(req.prompt.as_bytes()).await?;
        let _ = stdin.shutdown().await;
    }
    let stdout = child.stdout.take().context("missing claude stdout")?;
    let stderr = child.stderr.take().context("missing claude stderr")?;
    let log_err = req.log_ctx.clone();
    let err_secrets = secrets.clone();
    let stderr_task = tokio::spawn(async move {
        let mut reader = BufReader::new(stderr).lines();
        let mut tail = String::new();
        while let Ok(Some(line)) = reader.next_line().await {
            if let Some(ctx) = &log_err {
                ctx.log("stderr", &line);
            }
            if tail.len() < 4096 {
                tail.push_str(&line);
                tail.push('\n');
            }
        }
        redact_output(&tail, &err_secrets)
    });

    let mut lines = BufReader::new(stdout).lines();
    let mut cancel = req.cancel;
    let mut final_text = String::new();
    let mut is_error = false;
    let mut cancelled = false;

    loop {
        tokio::select! {
            changed = cancel.changed() => {
                if changed.is_ok() && *cancel.borrow() {
                    cancelled = true;
                    tree.kill();
                    let _ = child.kill().await;
                    break;
                }
            }
            line = lines.next_line() => {
                let Ok(Some(line)) = line else {
                    break;
                };
                if let Some(ctx) = &req.log_ctx {
                    ctx.log("stdout", &line);
                }
                if let Ok(event) = serde_json::from_str::<Value>(line.trim()) {
                    if event["type"].as_str() == Some("result") {
                        is_error = event["is_error"].as_bool().unwrap_or(false);
                        if let Some(result) = event["result"].as_str() {
                            final_text.clear();
                            push_bounded(&mut final_text, result);
                        }
                    } else if event["type"].as_str() == Some("assistant")
                        && let Some(blocks) = event["message"]["content"].as_array()
                    {
                        for block in blocks {
                            if block["type"].as_str() == Some("text")
                                && let Some(t) = block["text"].as_str()
                            {
                                push_bounded(&mut final_text, t);
                            }
                        }
                    }
                }
            }
        }
    }

    let status = child.wait().await?;
    let stderr_tail = stderr_task.await.unwrap_or_default();
    let text = redact_output(&final_text, &secrets);
    if cancelled {
        return Ok(RunnerResult {
            text,
            cancelled: true,
            error: Some("ticket cancelled".into()),
            failure_kind: Some(FailureKind::Lost),
        });
    }
    if is_error || !status.success() {
        let msg = if !stderr_tail.trim().is_empty() {
            stderr_tail.trim().to_owned()
        } else if !text.trim().is_empty() {
            text.clone()
        } else {
            format!("claude exited with {status}")
        };
        return Ok(RunnerResult {
            text,
            cancelled: false,
            error: Some(msg),
            failure_kind: Some(FailureKind::Unknown),
        });
    }
    Ok(RunnerResult {
        text,
        cancelled: false,
        error: None,
        failure_kind: None,
    })
}

async fn run_antigravity(req: RunnerRequest) -> Result<RunnerResult> {
    let secrets: Vec<String> = req.env.values().cloned().collect();
    let mut cmd = prepare_std_command(&req.bin, &req.cwd, &req.env);
    cmd.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .args(["acp", "--dangerously-skip-permissions"]);
    let (mut tree, mut child) = spawn_tree(cmd, "agy")
        .with_context(|| format!("failed to spawn agy at {}", req.bin.display()))?;
    let mut stdin = child.stdin.take().context("missing agy stdin")?;
    let stdout = child.stdout.take().context("missing agy stdout")?;
    let stderr = child.stderr.take().context("missing agy stderr")?;
    let log_err = req.log_ctx.clone();
    let err_secrets = secrets.clone();
    let stderr_task = tokio::spawn(async move {
        let mut reader = BufReader::new(stderr).lines();
        let mut tail = String::new();
        while let Ok(Some(line)) = reader.next_line().await {
            if let Some(ctx) = &log_err {
                ctx.log("stderr", &line);
            }
            if tail.len() < 4096 {
                tail.push_str(&line);
                tail.push('\n');
            }
        }
        redact_output(&tail, &err_secrets)
    });

    async fn send_rpc(stdin: &mut tokio::process::ChildStdin, msg: &Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(msg)?;
        bytes.push(b'\n');
        stdin.write_all(&bytes).await?;
        stdin.flush().await?;
        Ok(())
    }

    let mut lines = BufReader::new(stdout).lines();
    let mut cancel = req.cancel;

    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": {},
                "clientInfo": { "name": "vibeface", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
    )
    .await?;

    let mut session_id = String::new();
    let mut prompt_sent = false;
    let mut model_sent = false;
    let mut next_id: u64 = 2;
    let mut text = String::new();
    let mut error_msg: Option<String> = None;
    let mut cancelled = false;

    loop {
        tokio::select! {
            changed = cancel.changed() => {
                if changed.is_ok() && *cancel.borrow() {
                    cancelled = true;
                    tree.kill();
                    let _ = child.kill().await;
                    break;
                }
            }
            line = lines.next_line() => {
                let Ok(Some(line)) = line else {
                    break;
                };
                if let Some(ctx) = &req.log_ctx {
                    ctx.log("stdout", &line);
                }
                let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else {
                    continue;
                };
                if msg["method"].as_str() == Some("session/update") {
                    let update = msg["params"].get("update").unwrap_or(&msg["params"]);
                    if update["sessionUpdate"].as_str() == Some("agent_message_chunk")
                        && update["content"]["type"].as_str() == Some("text")
                        && let Some(chunk) = update["content"]["text"].as_str()
                    {
                        push_bounded(&mut text, chunk);
                    }
                    continue;
                }
                let id = msg["id"].as_u64();
                if let Some(err) = msg.get("error") {
                    let emsg = err["message"].as_str().unwrap_or("antigravity ACP error");
                    // Ignore unsupported session/set_model (-32601).
                    if err["code"].as_i64() == Some(-32601) && model_sent && !prompt_sent {
                        prompt_sent = true;
                        let pid = next_id;
                        next_id += 1;
                        let _ = pid;
                        send_rpc(
                            &mut stdin,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": 4,
                                "method": "session/prompt",
                                "params": {
                                    "sessionId": session_id,
                                    "prompt": [{ "type": "text", "text": req.prompt }],
                                }
                            }),
                        ).await?;
                        continue;
                    }
                    error_msg = Some(redact_output(emsg, &secrets));
                    let _ = child.kill().await;
                    break;
                }
                if id == Some(1) {
                    send_rpc(
                        &mut stdin,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": 2,
                            "method": "session/new",
                            "params": {
                                "cwd": req.cwd.to_string_lossy(),
                                "mcpServers": [],
                            }
                        }),
                    )
                    .await?;
                } else if id == Some(2) {
                    session_id = msg["result"]["sessionId"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    if session_id.is_empty() {
                        error_msg = Some("antigravity session/new returned no sessionId".into());
                        let _ = child.kill().await;
                        break;
                    }
                    if let Some(model) = req.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
                        model_sent = true;
                        send_rpc(
                            &mut stdin,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": 3,
                                "method": "session/set_model",
                                "params": {
                                    "sessionId": session_id,
                                    "modelId": model,
                                }
                            }),
                        )
                        .await?;
                    } else {
                        prompt_sent = true;
                        send_rpc(
                            &mut stdin,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": 4,
                                "method": "session/prompt",
                                "params": {
                                    "sessionId": session_id,
                                    "prompt": [{ "type": "text", "text": req.prompt }],
                                }
                            }),
                        )
                        .await?;
                    }
                } else if id == Some(3) && !prompt_sent {
                    prompt_sent = true;
                    send_rpc(
                        &mut stdin,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": 4,
                            "method": "session/prompt",
                            "params": {
                                "sessionId": session_id,
                                "prompt": [{ "type": "text", "text": req.prompt }],
                            }
                        }),
                    )
                    .await?;
                } else if id == Some(4) {
                    break;
                }
            }
        }
    }

    drop(stdin);
    tree.kill();
    let _ = child.kill().await;
    let _ = child.wait().await;
    let stderr_tail = stderr_task.await.unwrap_or_default();
    let text = redact_output(&text, &secrets);
    if cancelled {
        return Ok(RunnerResult {
            text,
            cancelled: true,
            error: Some("ticket cancelled".into()),
            failure_kind: Some(FailureKind::Lost),
        });
    }
    if let Some(err) = error_msg {
        return Ok(RunnerResult {
            text,
            cancelled: false,
            error: Some(err),
            failure_kind: Some(FailureKind::Unknown),
        });
    }
    if text.is_empty() && !stderr_tail.trim().is_empty() {
        return Ok(RunnerResult {
            text,
            cancelled: false,
            error: Some(stderr_tail.trim().to_owned()),
            failure_kind: Some(FailureKind::Unknown),
        });
    }
    Ok(RunnerResult {
        text,
        cancelled: false,
        error: None,
        failure_kind: None,
    })
}
