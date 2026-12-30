//! One-shot provider processes. Only confirmed tickets receive execution permissions and a
//! local log. Chat uses separate, tool-restricted arguments and never retries in ticket mode.

use crate::{model::*, providers::Provider, store::tickets::append_ticket_log_line};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::watch,
};
use vibeface_bridge::platform::tree::Tree;

#[cfg(test)]
mod tests;

const MAX_OUTPUT_BYTES: usize = MAX_TICKET_RESULT_BYTES;
const MAX_RUNNER_LINE_BYTES: usize = 1024 * 1024;
const MAX_STDERR_TAIL_BYTES: usize = 4096;
const MAX_EFFORT_BYTES: usize = 64;
const MAX_CHAT_PERMISSION_DENIALS: usize = 16;
const DEFAULT_CHAT_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_TICKET_TIMEOUT: Duration = Duration::from_secs(3600);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExecutionPurpose {
    /// Ordinary conversational turn (`node_chat` and persistent Bot turns).
    /// Must never select privileged flags, execute tools, persist sessions, or write ticket logs.
    ConversationalChat,
    /// Explicit privileged task ticket.
    /// Retains ticket-mode execution behavior and local ticket logging.
    PrivilegedTicket,
}

impl ExecutionPurpose {
    const fn from_is_chat(is_chat: bool) -> Self {
        if is_chat {
            Self::ConversationalChat
        } else {
            Self::PrivilegedTicket
        }
    }

    const fn timeout(self) -> Duration {
        match self {
            Self::ConversationalChat => DEFAULT_CHAT_TIMEOUT,
            Self::PrivilegedTicket => DEFAULT_TICKET_TIMEOUT,
        }
    }

    const fn allows_ticket_logs(self) -> bool {
        matches!(self, Self::PrivilegedTicket)
    }

    const fn cancelled_message(self) -> &'static str {
        match self {
            Self::ConversationalChat => "chat cancelled",
            Self::PrivilegedTicket => "ticket cancelled",
        }
    }
}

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

struct ValidatedRequest {
    purpose: ExecutionPurpose,
    provider: Provider,
    bin: PathBuf,
    env: BTreeMap<String, String>,
    cwd: PathBuf,
    model: Option<String>,
    effort: Option<String>,
    prompt: String,
    log_ctx: Option<TicketLogContext>,
    secrets: Vec<String>,
    cancel: watch::Receiver<bool>,
}

impl ValidatedRequest {
    fn try_from_runner(req: RunnerRequest) -> Result<Self> {
        let purpose = ExecutionPurpose::from_is_chat(req.is_chat);
        let secrets = collect_secrets(&req.env, req.log_ctx.as_ref());
        ensure!(
            req.cwd.is_dir(),
            "cwd is not a directory: {}",
            redact_output(&req.cwd.display().to_string(), &secrets)
        );
        let model = validate_cli_model(req.model.as_deref())?;
        let effort = validate_cli_effort(req.effort.as_deref())?;
        // Chat turns must never persist to ticket logs even if called with a log context.
        let log_ctx = if purpose.allows_ticket_logs() {
            req.log_ctx.map(|mut ctx| {
                for secret in &secrets {
                    if !ctx.secrets.contains(secret) {
                        ctx.secrets.push(secret.clone());
                    }
                }
                ctx
            })
        } else {
            None
        };
        Ok(Self {
            purpose,
            provider: req.provider,
            bin: req.bin,
            env: req.env,
            cwd: req.cwd,
            model,
            effort,
            prompt: req.prompt,
            log_ctx,
            secrets,
            cancel: req.cancel,
        })
    }
}

pub async fn run_provider_oneshot(req: RunnerRequest) -> Result<RunnerResult> {
    let req = ValidatedRequest::try_from_runner(req)?;
    if *req.cancel.borrow() {
        return Ok(RunnerResult {
            text: String::new(),
            cancelled: true,
            error: Some(req.purpose.cancelled_message().into()),
            failure_kind: Some(FailureKind::Lost),
        });
    }
    let timeout = req.purpose.timeout();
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

fn validate_cli_model(raw: Option<&str>) -> Result<Option<String>> {
    let Some(trimmed) = raw.map(str::trim).filter(|m| !m.is_empty()) else {
        return Ok(None);
    };
    validate_model(trimmed)?;
    Ok(Some(trimmed.to_owned()))
}

fn validate_cli_effort(raw: Option<&str>) -> Result<Option<String>> {
    let Some(trimmed) = raw.map(str::trim).filter(|e| !e.is_empty()) else {
        return Ok(None);
    };
    ensure!(
        !trimmed.starts_with('-')
            && trimmed.len() <= MAX_EFFORT_BYTES
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "invalid effort value"
    );
    Ok(Some(trimmed.to_owned()))
}

fn safe_cli_path(path: &Path) -> PathBuf {
    let starts_with_dash = path
        .as_os_str()
        .as_encoded_bytes()
        .first()
        .is_some_and(|&b| b == b'-');
    if starts_with_dash {
        Path::new(".").join(path)
    } else {
        path.to_path_buf()
    }
}

fn collect_secrets(
    env: &BTreeMap<String, String>,
    log_ctx: Option<&TicketLogContext>,
) -> Vec<String> {
    let mut secrets = Vec::new();
    for (key, value) in env {
        if value.len() >= 8 || (vibeface_bridge::credential_name(key) && value.len() >= 4) {
            secrets.push(value.clone());
        }
    }
    if let Some(ctx) = log_ctx {
        for secret in &ctx.secrets {
            if secret.len() >= 4 && !secrets.contains(secret) {
                secrets.push(secret.clone());
            }
        }
    }
    secrets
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
    let (tree, child) = Tree::spawn(cmd, &key, true).map_err(|error| {
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return anyhow::Error::new(vibeface_bridge::failure::ExecFailure::new(
                FailureKind::MissingBinary,
                "provider executable was not found",
            ));
        }
        error
    })?;
    Ok((KillTreeOnDrop(tree), child))
}

struct AbortTaskOnDrop(Option<tokio::task::JoinHandle<String>>);

impl AbortTaskOnDrop {
    async fn join(mut self) -> String {
        match self.0.take() {
            Some(handle) => handle.await.unwrap_or_default(),
            None => String::new(),
        }
    }
}

impl Drop for AbortTaskOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// Reads one newline-delimited line up to `MAX_RUNNER_LINE_BYTES`, discarding any excess bytes
/// until the next `\n` so huge single-line child outputs cannot allocate gigabytes.
async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> std::io::Result<Option<String>> {
    buf.clear();
    let mut overflowed = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() && !overflowed {
                return Ok(None);
            }
            break;
        }
        let (consume, found_newline) = match available.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (available.len(), false),
        };
        if !overflowed {
            let chunk = &available[..consume];
            let remaining = MAX_RUNNER_LINE_BYTES.saturating_sub(buf.len());
            if chunk.len() <= remaining {
                buf.extend_from_slice(chunk);
            } else {
                buf.extend_from_slice(&chunk[..remaining]);
                overflowed = true;
            }
        }
        reader.consume(consume);
        if found_newline {
            break;
        }
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    Ok(Some(String::from_utf8_lossy(buf).into_owned()))
}

fn append_stderr_tail(tail: &mut String, line: &str) {
    if tail.len() >= MAX_STDERR_TAIL_BYTES {
        return;
    }
    let remain = MAX_STDERR_TAIL_BYTES - tail.len();
    if line.len() < remain {
        tail.push_str(line);
        tail.push('\n');
    } else {
        let mut end = remain;
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        tail.push_str(&line[..end]);
    }
}

fn spawn_stderr_collector(
    stderr: tokio::process::ChildStderr,
    log_err: Option<TicketLogContext>,
    err_secrets: Vec<String>,
) -> AbortTaskOnDrop {
    AbortTaskOnDrop(Some(tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut raw = Vec::new();
        let mut tail = String::new();
        while let Ok(Some(line)) = read_bounded_line(&mut reader, &mut raw).await {
            if let Some(ctx) = &log_err {
                ctx.log("stderr", &line);
            }
            append_stderr_tail(&mut tail, &line);
        }
        redact_output(&tail, &err_secrets)
    })))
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

fn redact_reply(text: &str, purpose: ExecutionPurpose, secrets: &[String]) -> String {
    match purpose {
        ExecutionPurpose::ConversationalChat => crate::logging::redact_chat_reply(text, secrets),
        ExecutionPurpose::PrivilegedTicket => redact_output(text, secrets),
    }
}

fn redact_output(text: &str, secrets: &[String]) -> String {
    let mut s = crate::logging::scrub(text);
    s = crate::logging::redact(&s, secrets);
    for secret in secrets {
        if secret.len() >= 4 && secret.len() < 8 && s.contains(secret.as_str()) {
            s = s.replace(secret.as_str(), "[redacted]");
        }
    }
    let mut v = json!(s);
    crate::logging::blank_credentials_in(&mut v);
    if let Some(clean) = v.as_str() {
        s = clean.to_owned();
    }
    s
}

fn build_codex_args(
    purpose: ExecutionPurpose,
    cwd: &Path,
    model: Option<&str>,
    effort: Option<&str>,
) -> Vec<OsString> {
    let mut args = Vec::new();
    match purpose {
        ExecutionPurpose::ConversationalChat => {
            for arg in [
                "exec",
                "--json",
                "--skip-git-repo-check",
                "--sandbox",
                "read-only",
                "--ephemeral",
                "--ignore-user-config",
                "--ignore-rules",
                "-c",
                r#"approval_policy="never""#,
                "-c",
                r#"web_search="disabled""#,
                "-c",
                "mcp_servers={}",
                "--disable",
                "shell_tool",
                "--disable",
                "unified_exec",
                "--disable",
                "shell_snapshot",
                "--disable",
                "hooks",
                "--disable",
                "plugins",
                "--disable",
                "apps",
                "--disable",
                "browser_use",
                "--disable",
                "image_generation",
                "--disable",
                "view_image",
                "--disable",
                "sleep_tool",
                "-C",
            ] {
                args.push(OsString::from(arg));
            }
            args.push(safe_cli_path(cwd).into_os_string());
            if let Some(model) = model {
                args.push(OsString::from("-m"));
                args.push(OsString::from(model));
            }
            if let Some(effort) = effort {
                args.push(OsString::from("-c"));
                args.push(OsString::from(format!("model_reasoning_effort={effort}")));
            }
            args.push(OsString::from("-"));
        }
        ExecutionPurpose::PrivilegedTicket => {
            for arg in ["exec", "--json", "--skip-git-repo-check", "-C"] {
                args.push(OsString::from(arg));
            }
            args.push(safe_cli_path(cwd).into_os_string());
            if let Some(model) = model {
                args.push(OsString::from("-m"));
                args.push(OsString::from(model));
            }
            if let Some(effort) = effort {
                args.push(OsString::from("-c"));
                args.push(OsString::from(format!("model_reasoning_effort={effort}")));
            }
            args.push(OsString::from("--dangerously-bypass-approvals-and-sandbox"));
            args.push(OsString::from("-"));
        }
    }
    args
}

fn is_forbidden_codex_chat_item(item: &Value) -> bool {
    matches!(
        item["type"].as_str(),
        Some(
            "command_execution"
                | "file_change"
                | "mcp_tool_call"
                | "web_search"
                | "local_shell_call"
                | "function_call"
                | "custom_tool_call"
                | "tool_call"
        )
    )
}

fn build_claude_args(purpose: ExecutionPurpose, model: Option<&str>) -> Vec<OsString> {
    let mut args = Vec::new();
    match purpose {
        ExecutionPurpose::ConversationalChat => {
            for arg in [
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--tools",
                "",
                "--strict-mcp-config",
                "--setting-sources",
                "",
                "--settings",
                r#"{"disableAllHooks":true}"#,
                "--no-session-persistence",
                "--disable-slash-commands",
                "--permission-mode",
                "dontAsk",
            ] {
                args.push(OsString::from(arg));
            }
        }
        ExecutionPurpose::PrivilegedTicket => {
            for arg in [
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--dangerously-skip-permissions",
            ] {
                args.push(OsString::from(arg));
            }
        }
    }
    if let Some(model) = model {
        args.push(OsString::from("--model"));
        args.push(OsString::from(model));
    }
    args
}

fn is_forbidden_claude_chat_event(event: &Value) -> bool {
    if matches!(
        event["type"].as_str(),
        Some("control_request" | "tool_use" | "tool_result")
    ) {
        return true;
    }
    if event["type"].as_str() == Some("assistant")
        && let Some(blocks) = event["message"]["content"].as_array()
    {
        return blocks.iter().any(|block| {
            matches!(
                block["type"].as_str(),
                Some("tool_use" | "server_tool_use" | "mcp_tool_use")
            )
        });
    }
    false
}

fn build_antigravity_args(purpose: ExecutionPurpose) -> Vec<OsString> {
    match purpose {
        ExecutionPurpose::ConversationalChat => vec![
            OsString::from("acp"),
            OsString::from("--sandbox"),
            OsString::from("--include-default-customizations=false"),
        ],
        ExecutionPurpose::PrivilegedTicket => vec![
            OsString::from("acp"),
            OsString::from("--dangerously-skip-permissions"),
        ],
    }
}

fn deny_acp_permission(params: &Value) -> Value {
    let options = params["options"].as_array();
    for preferred in ["reject_once", "reject_always"] {
        if let Some(id) = options
            .into_iter()
            .flatten()
            .find(|option| option["kind"].as_str() == Some(preferred))
            .and_then(|option| option["optionId"].as_str())
            .filter(|v| !v.is_empty() && v.len() <= 256)
        {
            return json!({
                "outcome": {
                    "outcome": "selected",
                    "optionId": id,
                }
            });
        }
    }
    json!({
        "outcome": {
            "outcome": "cancelled",
        }
    })
}

fn ticket_acp_permission(params: &Value, current: bool) -> Value {
    let preferred = if current { "allow_once" } else { "reject_once" };
    if let Some(id) = params["options"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|option| option["kind"].as_str() == Some(preferred))
        .and_then(|option| option["optionId"].as_str())
        .filter(|v| !v.is_empty() && v.len() <= 256)
    {
        json!({
            "outcome": {
                "outcome": "selected",
                "optionId": id,
            }
        })
    } else {
        json!({
            "outcome": {
                "outcome": "cancelled",
            }
        })
    }
}

fn is_forbidden_acp_tool_update(update: &Value) -> bool {
    let Some(kind) = update["sessionUpdate"].as_str() else {
        return false;
    };
    if !matches!(kind, "tool_call" | "tool_call_update") {
        return false;
    }
    match update["status"].as_str() {
        Some("pending" | "failed" | "cancelled" | "canceled" | "rejected" | "denied") => false,
        None if kind == "tool_call"
            && update.get("rawOutput").is_none()
            && update.get("content").is_none() =>
        {
            false
        }
        _ => true,
    }
}

async fn run_codex(req: ValidatedRequest) -> Result<RunnerResult> {
    let mut cmd = prepare_std_command(&req.bin, &req.cwd, &req.env);
    cmd.args(build_codex_args(
        req.purpose,
        &req.cwd,
        req.model.as_deref(),
        req.effort.as_deref(),
    ));

    let (mut tree, mut child) = spawn_tree(cmd, "codex").with_context(|| {
        format!(
            "failed to spawn codex at {}",
            redact_output(&req.bin.display().to_string(), &req.secrets)
        )
    })?;
    if let Some(mut stdin) = child.stdin.take() {
        if let Err(err) = stdin.write_all(req.prompt.as_bytes()).await
            && err.kind() != std::io::ErrorKind::BrokenPipe
        {
            return Err(err.into());
        }
        let _ = stdin.shutdown().await;
    }
    let stdout = child.stdout.take().context("missing codex stdout")?;
    let stderr = child.stderr.take().context("missing codex stderr")?;
    let stderr_task = spawn_stderr_collector(stderr, req.log_ctx.clone(), req.secrets.clone());

    let mut reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    let mut cancel = req.cancel;
    let mut final_text = String::new();
    let mut error_msg: Option<String> = None;
    let mut failed = false;
    let mut rejected_tool = false;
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
            line = read_bounded_line(&mut reader, &mut line_buf) => {
                let Ok(Some(line)) = line else {
                    break;
                };
                if let Some(ctx) = &req.log_ctx {
                    ctx.log("stdout", &line);
                }
                if let Ok(event) = serde_json::from_str::<Value>(line.trim()) {
                    let kind = event["type"].as_str().unwrap_or_default();
                    if req.purpose == ExecutionPurpose::ConversationalChat
                        && matches!(kind, "item.started" | "item.updated" | "item.completed")
                        && is_forbidden_codex_chat_item(&event["item"])
                    {
                        rejected_tool = true;
                        error_msg =
                            Some("tool execution is forbidden in conversational chat".into());
                        final_text.clear();
                        tree.kill();
                        let _ = child.kill().await;
                        break;
                    }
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
                            error_msg = Some(redact_output(msg, &req.secrets));
                        }
                    }
                }
            }
        }
    }

    let status = child.wait().await?;
    let stderr_tail = stderr_task.join().await;
    let text = redact_reply(&final_text, req.purpose, &req.secrets);
    if cancelled {
        return Ok(RunnerResult {
            text,
            cancelled: true,
            error: Some(req.purpose.cancelled_message().into()),
            failure_kind: Some(FailureKind::Lost),
        });
    }
    if rejected_tool {
        return Ok(RunnerResult {
            text: String::new(),
            cancelled: false,
            error: Some(
                error_msg
                    .unwrap_or_else(|| "tool execution is forbidden in conversational chat".into()),
            ),
            failure_kind: Some(FailureKind::Rejected),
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
            error: Some(redact_output(&msg, &req.secrets)),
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

async fn run_claude(req: ValidatedRequest) -> Result<RunnerResult> {
    let mut cmd = prepare_std_command(&req.bin, &req.cwd, &req.env);
    cmd.args(build_claude_args(req.purpose, req.model.as_deref()));
    let (mut tree, mut child) = spawn_tree(cmd, "claude").with_context(|| {
        format!(
            "failed to spawn claude at {}",
            redact_output(&req.bin.display().to_string(), &req.secrets)
        )
    })?;
    if let Some(mut stdin) = child.stdin.take() {
        if let Err(err) = stdin.write_all(req.prompt.as_bytes()).await
            && err.kind() != std::io::ErrorKind::BrokenPipe
        {
            return Err(err.into());
        }
        let _ = stdin.shutdown().await;
    }
    let stdout = child.stdout.take().context("missing claude stdout")?;
    let stderr = child.stderr.take().context("missing claude stderr")?;
    let stderr_task = spawn_stderr_collector(stderr, req.log_ctx.clone(), req.secrets.clone());

    let mut reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    let mut cancel = req.cancel;
    let mut final_text = String::new();
    let mut is_error = false;
    let mut rejected_tool = false;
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
            line = read_bounded_line(&mut reader, &mut line_buf) => {
                let Ok(Some(line)) = line else {
                    break;
                };
                if let Some(ctx) = &req.log_ctx {
                    ctx.log("stdout", &line);
                }
                if let Ok(event) = serde_json::from_str::<Value>(line.trim()) {
                    if req.purpose == ExecutionPurpose::ConversationalChat
                        && is_forbidden_claude_chat_event(&event)
                    {
                        rejected_tool = true;
                        final_text.clear();
                        tree.kill();
                        let _ = child.kill().await;
                        break;
                    }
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
    let stderr_tail = stderr_task.join().await;
    let text = redact_reply(&final_text, req.purpose, &req.secrets);
    if cancelled {
        return Ok(RunnerResult {
            text,
            cancelled: true,
            error: Some(req.purpose.cancelled_message().into()),
            failure_kind: Some(FailureKind::Lost),
        });
    }
    if rejected_tool {
        return Ok(RunnerResult {
            text: String::new(),
            cancelled: false,
            error: Some("tool execution is forbidden in conversational chat".into()),
            failure_kind: Some(FailureKind::Rejected),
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
            error: Some(redact_output(&msg, &req.secrets)),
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

async fn run_antigravity(req: ValidatedRequest) -> Result<RunnerResult> {
    let mut cmd = prepare_std_command(&req.bin, &req.cwd, &req.env);
    cmd.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .args(build_antigravity_args(req.purpose));
    let (mut tree, mut child) = spawn_tree(cmd, "agy").with_context(|| {
        format!(
            "failed to spawn agy at {}",
            redact_output(&req.bin.display().to_string(), &req.secrets)
        )
    })?;
    let mut stdin = child.stdin.take().context("missing agy stdin")?;
    let stdout = child.stdout.take().context("missing agy stdout")?;
    let stderr = child.stderr.take().context("missing agy stderr")?;
    let stderr_task = spawn_stderr_collector(stderr, req.log_ctx.clone(), req.secrets.clone());

    async fn send_rpc(stdin: &mut tokio::process::ChildStdin, msg: &Value) -> Result<bool> {
        let mut bytes = serde_json::to_vec(msg)?;
        bytes.push(b'\n');
        match stdin.write_all(&bytes).await {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => return Ok(false),
            Err(err) => return Err(err.into()),
        }
        match stdin.flush().await {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    let mut reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    let mut cancel = req.cancel;
    let client_capabilities = match req.purpose {
        ExecutionPurpose::ConversationalChat => json!({
            "fs": { "readTextFile": false, "writeTextFile": false },
            "terminal": false
        }),
        ExecutionPurpose::PrivilegedTicket => json!({}),
    };

    let init_written = send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": client_capabilities,
                "clientInfo": { "name": "vibeface", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
    )
    .await?;

    let mut session_id = String::new();
    let mut prompt_sent = false;
    let mut prompt_completed = false;
    let mut model_sent = false;
    let mut denied_requests: usize = 0;
    let mut text = String::new();
    let mut error_msg: Option<String> = None;
    let mut failure_kind: Option<FailureKind> = None;
    let mut cancelled = false;

    if init_written {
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
                line = read_bounded_line(&mut reader, &mut line_buf) => {
                    let Ok(Some(line)) = line else {
                        break;
                    };
                    if let Some(ctx) = &req.log_ctx {
                        ctx.log("stdout", &line);
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else {
                        continue;
                    };
                    if let Some(method) = msg["method"].as_str() {
                        if let Some(rpc_id) = msg.get("id").filter(|id| !id.is_null()).cloned() {
                            let params = &msg["params"];
                            match (req.purpose, method) {
                                (ExecutionPurpose::ConversationalChat, "session/request_permission") => {
                                    let denial = deny_acp_permission(params);
                                    if !send_rpc(
                                        &mut stdin,
                                        &json!({
                                            "jsonrpc": "2.0",
                                            "id": rpc_id,
                                            "result": denial,
                                        }),
                                    )
                                    .await?
                                    {
                                        break;
                                    }
                                    denied_requests += 1;
                                    if denied_requests > MAX_CHAT_PERMISSION_DENIALS {
                                        failure_kind = Some(FailureKind::Rejected);
                                        error_msg = Some(
                                            "too many denied permission requests in conversational chat"
                                                .into(),
                                        );
                                        text.clear();
                                        tree.kill();
                                        let _ = child.kill().await;
                                        break;
                                    }
                                }
                                (ExecutionPurpose::ConversationalChat, _) => {
                                    if !send_rpc(
                                        &mut stdin,
                                        &json!({
                                            "jsonrpc": "2.0",
                                            "id": rpc_id,
                                            "error": {
                                                "code": -32601,
                                                "message": "Client method is disabled in conversational chat",
                                            },
                                        }),
                                    )
                                    .await?
                                    {
                                        break;
                                    }
                                    if method.starts_with("fs/") || method.starts_with("terminal/") {
                                        denied_requests += 1;
                                        if denied_requests > MAX_CHAT_PERMISSION_DENIALS {
                                            failure_kind = Some(FailureKind::Rejected);
                                            error_msg = Some(
                                                "client tool capabilities are forbidden in conversational chat"
                                                    .into(),
                                            );
                                            text.clear();
                                            tree.kill();
                                            let _ = child.kill().await;
                                            break;
                                        }
                                    }
                                }
                                (ExecutionPurpose::PrivilegedTicket, "session/request_permission") => {
                                    let current = !session_id.is_empty()
                                        && params["sessionId"].as_str()
                                            == Some(session_id.as_str());
                                    let reply = ticket_acp_permission(params, current);
                                    if !send_rpc(
                                        &mut stdin,
                                        &json!({
                                            "jsonrpc": "2.0",
                                            "id": rpc_id,
                                            "result": reply,
                                        }),
                                    )
                                    .await?
                                    {
                                        break;
                                    }
                                }
                                (ExecutionPurpose::PrivilegedTicket, _) => {
                                    if !send_rpc(
                                        &mut stdin,
                                        &json!({
                                            "jsonrpc": "2.0",
                                            "id": rpc_id,
                                            "error": {
                                                "code": -32601,
                                                "message": "Client method is not supported",
                                            },
                                        }),
                                    )
                                    .await?
                                    {
                                        break;
                                    }
                                }
                            }
                            continue;
                        }
                        if method == "session/update" {
                            let update = msg["params"].get("update").unwrap_or(&msg["params"]);
                            if req.purpose == ExecutionPurpose::ConversationalChat
                                && is_forbidden_acp_tool_update(update)
                            {
                                failure_kind = Some(FailureKind::Rejected);
                                error_msg = Some(
                                    "tool execution is forbidden in conversational chat".into(),
                                );
                                text.clear();
                                tree.kill();
                                let _ = child.kill().await;
                                break;
                            }
                            if update["sessionUpdate"].as_str() == Some("agent_message_chunk")
                                && update["content"]["type"].as_str() == Some("text")
                                && let Some(chunk) = update["content"]["text"].as_str()
                            {
                                push_bounded(&mut text, chunk);
                            }
                        }
                        continue;
                    }
                    let id = msg["id"].as_u64();
                    if let Some(err) = msg.get("error") {
                        let emsg = err["message"].as_str().unwrap_or("antigravity ACP error");
                        // Ignore unsupported session/set_model (-32601).
                        if id == Some(3)
                            && err["code"].as_i64() == Some(-32601)
                            && model_sent
                            && !prompt_sent
                        {
                            prompt_sent = true;
                            if !send_rpc(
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
                            .await?
                            {
                                break;
                            }
                            continue;
                        }
                        error_msg = Some(redact_output(emsg, &req.secrets));
                        tree.kill();
                        let _ = child.kill().await;
                        break;
                    }
                    if id == Some(1) {
                        if !send_rpc(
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
                        .await?
                        {
                            break;
                        }
                    } else if id == Some(2) {
                        session_id = msg["result"]["sessionId"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        if session_id.is_empty() {
                            error_msg =
                                Some("antigravity session/new returned no sessionId".into());
                            tree.kill();
                            let _ = child.kill().await;
                            break;
                        }
                        if let Some(model) = req.model.as_deref() {
                            model_sent = true;
                            if !send_rpc(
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
                            .await?
                            {
                                break;
                            }
                        } else {
                            prompt_sent = true;
                            if !send_rpc(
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
                            .await?
                            {
                                break;
                            }
                        }
                    } else if id == Some(3) && !prompt_sent {
                        prompt_sent = true;
                        if !send_rpc(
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
                        .await?
                        {
                            break;
                        }
                    } else if id == Some(4) {
                        prompt_completed = true;
                        break;
                    }
                }
            }
        }
    }

    drop(stdin);
    let status = if prompt_completed || cancelled || error_msg.is_some() {
        tree.kill();
        let _ = child.kill().await;
        child.wait().await.ok()
    } else {
        let status = match tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
            Ok(Ok(status)) => Some(status),
            _ => {
                tree.kill();
                let _ = child.kill().await;
                child.wait().await.ok()
            }
        };
        tree.kill();
        status
    };
    let stderr_tail = stderr_task.join().await;
    let text = redact_reply(&text, req.purpose, &req.secrets);
    if cancelled {
        return Ok(RunnerResult {
            text,
            cancelled: true,
            error: Some(req.purpose.cancelled_message().into()),
            failure_kind: Some(FailureKind::Lost),
        });
    }
    if let Some(err) = error_msg {
        return Ok(RunnerResult {
            text,
            cancelled: false,
            error: Some(redact_output(&err, &req.secrets)),
            failure_kind: Some(failure_kind.unwrap_or(FailureKind::Unknown)),
        });
    }
    if !prompt_completed {
        let msg = if !stderr_tail.trim().is_empty() {
            stderr_tail.trim().to_owned()
        } else if let Some(status) = status {
            format!("antigravity ACP exited before completing prompt ({status})")
        } else {
            "antigravity ACP exited before completing prompt".into()
        };
        return Ok(RunnerResult {
            text: String::new(),
            cancelled: false,
            error: Some(redact_output(&msg, &req.secrets)),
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
