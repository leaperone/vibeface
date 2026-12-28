//! Non-interactive onboarding helpers: fail-closed JSON errors, private secret IO,
//! bounded invite reading, and sanitized approval/invitation receipts.

use anyhow::{Context, Result, ensure};
use clap::error::{ContextKind, ErrorKind};
use reqwest::Url;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use vibeface_bridge::platform::privatefs;
use vibeface_control::{
    inspection::Inspection,
    maintenance::{self, SecretString},
};
use zeroize::Zeroizing;

pub(crate) const MAX_INVITE_BYTES: usize = 4096;
const MAX_PASSPHRASE_BYTES: usize = 1024;
const MIN_PASSPHRASE_BYTES: usize = 12;
const MAX_CODE_BYTES: usize = 64;

#[derive(Debug, Clone)]
pub(crate) struct MachineError {
    pub(crate) code: &'static str,
    pub(crate) message: String,
    pub(crate) action: Option<&'static str>,
}

impl MachineError {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            action: None,
        }
    }

    pub(crate) fn with_action(
        code: &'static str,
        message: impl Into<String>,
        action: &'static str,
    ) -> Self {
        Self {
            code,
            message: message.into(),
            action: Some(action),
        }
    }

    pub(crate) fn missing_passphrase() -> Self {
        Self::with_action(
            "missing_passphrase",
            "client key passphrase is required in non-interactive mode",
            "provide --passphrase-file FILE, VIBEFACE_CLIENT_PASSPHRASE_FILE, or --passphrase-fd FD",
        )
    }

    pub(crate) fn conflicting_passphrase_sources() -> Self {
        Self::with_action(
            "conflicting_passphrase_sources",
            "use either --passphrase-fd or --passphrase-file, not both",
            "pass only one client key passphrase source",
        )
    }

    pub(crate) fn invalid_passphrase(label: &str) -> Self {
        Self::new(
            "invalid_passphrase",
            format!("{label} must contain 12 to 1024 UTF-8 bytes on one line"),
        )
    }

    pub(crate) fn missing_recovery_password() -> Self {
        Self::with_action(
            "missing_recovery_password",
            "recovery password is required in non-interactive mode",
            "provide --recovery-password-file FILE or --recovery-password-fd FD",
        )
    }

    pub(crate) fn conflicting_recovery_password_sources() -> Self {
        Self::with_action(
            "conflicting_recovery_password_sources",
            "use either --recovery-password-fd or --recovery-password-file, not both",
            "pass only one recovery password source",
        )
    }

    pub(crate) fn missing_approval_code() -> Self {
        Self::with_action(
            "missing_approval_code",
            "approval short code is required in non-interactive mode",
            "run client confirm-join <join-id>, observe the joining device's code, then pass --code-file FILE or --code CODE",
        )
    }

    pub(crate) fn invalid_approval_code() -> Self {
        Self::new(
            "invalid_approval_code",
            "approval short code must be nonempty text on one line",
        )
    }

    pub(crate) fn code_mismatch() -> Self {
        Self::with_action(
            "code_mismatch",
            "the codes differ: someone may sit between the devices; reject this join",
            "run client approve <join-id> --reject",
        )
    }

    pub(crate) fn invite_in_argv_forbidden() -> Self {
        Self::with_action(
            "invite_in_argv_forbidden",
            "do not pass an invitation link on the command line in machine mode",
            "pass '-' and supply the invitation link on standard input",
        )
    }

    pub(crate) fn invalid_invite(detail: &'static str) -> Self {
        Self::new("invalid_invite", detail)
    }

    pub(crate) fn secret_file_error(label: &'static str, detail: &'static str) -> Self {
        Self::new("secret_file_error", format!("{label}: {detail}"))
    }

    pub(crate) fn non_interactive_enroll_requires_code_channel() -> Self {
        Self::with_action(
            "missing_code_channel",
            "client enroll --json requires --no-wait or --code-output FILE to observe the confirmation code",
            "pass --no-wait (then poll with --resume --no-wait) or pass --code-output FILE",
        )
    }

    pub(crate) fn non_interactive_join_requires_code_channel() -> Self {
        Self::with_action(
            "missing_code_channel",
            "vibeface join --json requires --no-wait or --code-output FILE to observe the confirmation code",
            "pass --no-wait (then poll with client node-join-status) or pass --code-output FILE",
        )
    }

    pub(crate) fn missing_enroll_gateway() -> Self {
        Self::with_action(
            "missing_gateway_url",
            "enrollment target requires --url (the local Node does not match this invitation and the ticket has no direct LAN address)",
            "pass --url <GATEWAY_ORIGIN> for the inviting Node's Gateway, or --data-dir pointing to the inviting local Node",
        )
    }

    pub(crate) fn init_config_conflict(flags: &[&'static str]) -> Self {
        Self::with_action(
            "init_config_conflict",
            format!(
                "node is already initialized with different configuration ({}); existing configuration was preserved",
                flags.join(", ")
            ),
            "omit conflicting init flags to inspect the existing Node, or use vibeface config set / vibeface node configure to change settings",
        )
    }

    pub(crate) fn node_not_running(detail: &'static str) -> Self {
        Self::with_action(
            "node_not_running",
            detail,
            "start the local Node with vibeface serve before running this command",
        )
    }
}

impl std::fmt::Display for MachineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MachineError {}

pub(crate) fn argv_requests_json() -> bool {
    for arg in std::env::args_os().skip(1) {
        if arg == "--" {
            break;
        }
        if arg == "--json" {
            return true;
        }
    }
    false
}

pub(crate) fn print_json(value: &Value, compact: bool) -> Result<()> {
    if compact {
        println!("{}", serde_json::to_string(value)?);
    } else {
        println!("{}", serde_json::to_string_pretty(value)?);
    }
    Ok(())
}

/// Keep the receipt key typed across anyhow contexts. It must survive a lost response
/// even if the CLI generated it, without printing the submitted message or body.
#[derive(Debug)]
pub(crate) struct WriteRequest {
    pub method: &'static str,
    pub call_ref: String,
    pub target_node: String,
}

impl std::fmt::Display for WriteRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} (call_ref={}, target_node={})",
            self.method, self.call_ref, self.target_node
        )
    }
}

pub(crate) fn json_error_payload(error: &anyhow::Error) -> Value {
    if let Some(ended) = error.downcast_ref::<vibeface_client::EnrollmentEnded>() {
        return json!({
            "ok":false,
            "error":{
                "code":"enrollment_ended",
                "join_id":ended.join_id,
                "status":ended.status,
                "message":"The original enrollment has ended.",
                "action":"Review this request, then use client discard-enrollment before accepting another invite."
            }
        });
    }
    if let Some(machine) = error.downcast_ref::<MachineError>() {
        let mut inner = json!({
            "code": machine.code,
            "message": sanitize_error_message(&machine.message),
        });
        if let Some(action) = machine.action {
            inner["action"] = json!(action);
        }
        return json!({ "ok": false, "error": inner });
    }
    if error.is::<vibeface_protocol::OutcomeUnknown>() {
        let mut payload = json!({
            "ok":false,
            "error":{
                "code":vibeface_protocol::OutcomeUnknown::CODE,
                "message":"The device did not confirm the result.",
                "action":"Read the original operation's status before retrying with the same request and target."
            }
        });
        if let Some(request) = error.downcast_ref::<WriteRequest>() {
            payload["error"]["method"] = json!(request.method);
            payload["error"]["call_ref"] = json!(request.call_ref);
            payload["error"]["target_node"] = json!(request.target_node);
        }
        return payload;
    }
    let code = if error.downcast_ref::<maintenance::Busy>().is_some() {
        "node_busy"
    } else if error.is::<maintenance::Refused>() || error.is::<vibeface_client::Refused>() {
        "request_refused"
    } else {
        "operation_failed"
    };
    let raw = format!("{error:#}");
    json!({
        "ok": false,
        "error": {
            "code": code,
            "message": sanitize_error_message(&raw),
        }
    })
}

/// Produce a sanitized JSON error payload for clap argument parsing errors without ever
/// reprinting raw values, URLs, secret paths, or the raw command line.
pub(crate) fn json_clap_error_payload(error: &clap::Error) -> Value {
    let message = match error.kind() {
        ErrorKind::MissingRequiredArgument => {
            let missing = error
                .get(ContextKind::InvalidArg)
                .map(|v| sanitize_error_message(&v.to_string()))
                .filter(|s| !s.is_empty());
            match missing {
                Some(arg) => format!("missing required argument: {arg}"),
                None => "missing required CLI argument".to_owned(),
            }
        }
        ErrorKind::ArgumentConflict => {
            let arg = error
                .get(ContextKind::InvalidArg)
                .map(|v| sanitize_error_message(&v.to_string()))
                .filter(|s| !s.is_empty());
            match arg {
                Some(arg) => format!("conflicting CLI arguments involving {arg}"),
                None => "conflicting CLI arguments".to_owned(),
            }
        }
        ErrorKind::InvalidValue | ErrorKind::ValueValidation => {
            let arg = error
                .get(ContextKind::InvalidArg)
                .map(|v| sanitize_error_message(&v.to_string()))
                .filter(|s| !s.is_empty());
            match arg {
                Some(arg) => format!("invalid value for {arg}"),
                None => "invalid value for CLI argument".to_owned(),
            }
        }
        ErrorKind::MissingSubcommand | ErrorKind::InvalidSubcommand => {
            "missing or unknown subcommand".to_owned()
        }
        ErrorKind::TooManyValues | ErrorKind::TooFewValues | ErrorKind::WrongNumberOfValues => {
            "wrong number of values for CLI argument".to_owned()
        }
        ErrorKind::UnknownArgument => "unknown CLI argument".to_owned(),
        _ => "invalid CLI arguments".to_owned(),
    };
    json!({
        "ok": false,
        "error": {
            "code": "invalid_arguments",
            "message": message,
            "action": "run with --help to inspect required options",
        }
    })
}

/// Defense-in-depth redaction for error strings emitted by machine commands.
/// Never reprints URLs, invite tickets, or short confirmation codes.
pub(crate) fn sanitize_error_message(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut first = true;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !first {
            out.push_str("; ");
        }
        first = false;
        let mut prev_was_code_label = false;
        for (idx, token) in trimmed.split_whitespace().enumerate() {
            if idx > 0 {
                out.push(' ');
            }
            let cleaned = redact_token(token, prev_was_code_label);
            let lower = token
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_ascii_lowercase();
            prev_was_code_label =
                matches!(lower.as_str(), "code" | "sas") || token.contains("安全码");
            out.push_str(&cleaned);
        }
    }
    if out.is_empty() {
        "operation failed".to_owned()
    } else {
        out
    }
}

fn redact_token(token: &str, after_code_label: bool) -> String {
    let trimmed = token.trim_matches(|c: char| {
        matches!(
            c,
            '\'' | '"' | '`' | '(' | ')' | '[' | ']' | ',' | ';' | '.'
        )
    });
    let lower = trimmed.to_ascii_lowercase();
    if ["http://", "https://", "ws://", "wss://", "vibeface://"]
        .iter()
        .any(|scheme| lower.contains(scheme))
    {
        return "<redacted-url>".to_owned();
    }
    if lower.contains("vibeface1") {
        return "<redacted-invite>".to_owned();
    }
    if looks_like_short_code(trimmed, after_code_label) {
        return "<redacted-code>".to_owned();
    }
    token.to_owned()
}

fn looks_like_short_code(token: &str, after_code_label: bool) -> bool {
    let bytes = token.as_bytes();
    // 6-digit grouped SAS code like 123-456
    if bytes.len() == 7
        && bytes[3] == b'-'
        && bytes[..3].iter().all(u8::is_ascii_digit)
        && bytes[4..].iter().all(u8::is_ascii_digit)
    {
        return true;
    }
    // Plain 6-digit code following a "code" / "安全码" label
    if after_code_label && bytes.len() == 6 && bytes.iter().all(u8::is_ascii_digit) {
        return true;
    }
    false
}

/// Validates a single-line UTF-8 passphrase/password without ever echoing its value.
pub(crate) fn validate_passphrase_text(raw: &str, label: &str) -> Result<SecretString> {
    let trimmed = strip_one_line_ending(raw);
    if !(MIN_PASSPHRASE_BYTES..=MAX_PASSPHRASE_BYTES).contains(&trimmed.len())
        || trimmed.bytes().any(|b| matches!(b, b'\n' | b'\r' | 0))
    {
        return Err(MachineError::invalid_passphrase(label).into());
    }
    Ok(SecretString::new(trimmed.to_owned()))
}

fn strip_one_line_ending(raw: &str) -> &str {
    let stripped = raw.strip_suffix('\n').unwrap_or(raw);
    stripped.strip_suffix('\r').unwrap_or(stripped)
}

fn classify_private_read_error(error: &anyhow::Error, label: &'static str) -> MachineError {
    if let Some(io_err) = error.downcast_ref::<io::Error>() {
        return match io_err.kind() {
            io::ErrorKind::NotFound => {
                MachineError::secret_file_error(label, "file does not exist")
            }
            io::ErrorKind::PermissionDenied => {
                MachineError::secret_file_error(label, "permission denied")
            }
            _ => MachineError::secret_file_error(label, "cannot read private file"),
        };
    }
    let text = format!("{error:#}");
    if text.contains("regular file") {
        MachineError::secret_file_error(
            label,
            "must be a regular file (symlinks and directories are refused)",
        )
    } else if text.contains("size limit") {
        MachineError::secret_file_error(label, "exceeds its size limit")
    } else if text.contains("reachable only by the account") || text.contains("protection of") {
        MachineError::secret_file_error(
            label,
            "must be readable and writable only by the current account (mode 0600 on Unix)",
        )
    } else {
        MachineError::secret_file_error(label, "cannot read private file")
    }
}

/// Reads a single-line passphrase/password from an owner-only regular file.
/// Never echoes the path or file contents in any error.
pub(crate) fn read_private_passphrase_file(
    path: &Path,
    label: &'static str,
) -> Result<SecretString> {
    let bytes = Zeroizing::new(
        privatefs::read_private_bounded(path, (MAX_PASSPHRASE_BYTES + 2) as u64, label)
            .map_err(|error| classify_private_read_error(&error, label))?,
    );
    let text = std::str::from_utf8(&bytes).map_err(|_| MachineError::invalid_passphrase(label))?;
    validate_passphrase_text(text, label)
}

/// Reads a recovery password from `--recovery-password-file`, `--recovery-password-fd`, or TTY.
/// When `allow_tty` is false (e.g. `--json`), fails closed without opening `/dev/tty`.
pub(crate) fn read_recovery_password(
    file: Option<&Path>,
    fd: Option<i64>,
    label: &'static str,
    confirm: bool,
    allow_tty: bool,
) -> Result<SecretString> {
    match (file, fd) {
        (Some(_), Some(_)) => Err(MachineError::conflicting_recovery_password_sources().into()),
        (Some(path), None) => read_private_passphrase_file(path, "recovery password file"),
        (None, Some(fd)) => crate::read_passphrase(Some(fd), label, false),
        (None, None) => {
            if allow_tty {
                crate::read_passphrase(None, label, confirm)
            } else {
                Err(MachineError::missing_recovery_password().into())
            }
        }
    }
}

/// Reads a short approval code from an owner-only regular file.
/// Never echoes the path or code in any error.
pub(crate) fn read_private_code_file(path: &Path) -> Result<Zeroizing<String>> {
    let bytes = Zeroizing::new(
        privatefs::read_private_bounded(path, (MAX_CODE_BYTES + 2) as u64, "approval code file")
            .map_err(|error| classify_private_read_error(&error, "approval code file"))?,
    );
    let text = std::str::from_utf8(&bytes).map_err(|_| MachineError::invalid_approval_code())?;
    validate_approval_code(text.to_owned())
}

pub(crate) fn validate_approval_code(raw: String) -> Result<Zeroizing<String>> {
    let raw = Zeroizing::new(raw);
    let trimmed = strip_one_line_ending(raw.as_str()).trim();
    if trimmed.is_empty() || trimmed.len() > MAX_CODE_BYTES || trimmed.chars().any(char::is_control)
    {
        return Err(MachineError::invalid_approval_code().into());
    }
    Ok(Zeroizing::new(trimmed.to_owned()))
}

/// Reads an invitation link from stdin (`-`) or an argument (only when `allow_argv` is true).
/// Bounded to 4096 bytes and never echoes the invitation content in any error.
pub(crate) fn read_bounded_invite(link: String, allow_argv: bool) -> Result<Zeroizing<String>> {
    let mut link = Zeroizing::new(link);
    if link.as_str() == "-" {
        link.clear();
        io::stdin()
            .take(MAX_INVITE_BYTES as u64 + 1)
            .read_to_string(&mut link)
            .context("cannot read the invite from standard input")?;
    } else if !allow_argv {
        return Err(MachineError::invite_in_argv_forbidden().into());
    }
    validate_bounded_invite(&link)
}

pub(crate) fn validate_bounded_invite(raw: &str) -> Result<Zeroizing<String>> {
    if raw.len() > MAX_INVITE_BYTES {
        return Err(MachineError::invalid_invite("invite exceeds 4096 bytes").into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(
            MachineError::invalid_invite("invite must be a nonempty link on one line").into(),
        );
    }
    Ok(Zeroizing::new(trimmed.to_owned()))
}

/// Validates upfront that `path` is a valid destination for a new private output file without
/// creating it yet. Refuses existing files, symlinks, and missing parent directories.
/// Never echoes `path` in any error.
pub(crate) fn ensure_new_private_output_target(path: &Path, label: &'static str) -> Result<()> {
    let Some(name) = path.file_name() else {
        return Err(MachineError::secret_file_error(label, "target path has no file name").into());
    };
    if name.is_empty() {
        return Err(MachineError::secret_file_error(label, "target path has no file name").into());
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent_meta = fs::metadata(parent).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            MachineError::secret_file_error(label, "parent directory does not exist")
        } else {
            MachineError::secret_file_error(label, "parent directory is not accessible")
        }
    })?;
    if !parent_meta.is_dir() {
        return Err(
            MachineError::secret_file_error(label, "parent path is not a directory").into(),
        );
    }
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(MachineError::secret_file_error(
            label,
            "target file already exists; choose a new path",
        )
        .into()),
        Err(_) => {
            Err(MachineError::secret_file_error(label, "cannot inspect target file path").into())
        }
    }
}

/// Writes `secret` (followed by a newline) to a brand-new owner-only file at `path`.
/// Uses atomic sibling-temp publication on all platforms so concurrent readers never observe
/// partial content, and refuses existing files or symlinks. Never echoes `path` or `secret`.
pub(crate) fn write_new_private_secret(
    path: &Path,
    secret: &str,
    label: &'static str,
) -> Result<()> {
    ensure_new_private_output_target(path, label)?;
    let content = Zeroizing::new(format!("{secret}\n"));
    publish_new_private_atomic(path, content.as_bytes(), label)
}

fn publish_new_private_atomic(path: &Path, bytes: &[u8], label: &'static str) -> Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| MachineError::secret_file_error(label, "target path has no file name"))?
        .to_string_lossy();
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let temp = parent.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4()));

    let write_res = (|| -> io::Result<()> {
        let mut file = privatefs::create_new(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::hard_link(&temp, path)
    })();

    if let Err(error) = write_res {
        let _ = fs::remove_file(&temp);
        return Err(match error.kind() {
            io::ErrorKind::AlreadyExists => MachineError::secret_file_error(
                label,
                "target file already exists; choose a new path",
            ),
            io::ErrorKind::PermissionDenied => {
                MachineError::secret_file_error(label, "permission denied writing private file")
            }
            _ => MachineError::secret_file_error(label, "cannot write private output file"),
        }
        .into());
    }
    let sync_err = privatefs::sync_dir(parent).err();
    let _ = fs::remove_file(&temp);
    if sync_err.is_some() || privatefs::sync_dir(parent).is_err() {
        return Err(MachineError::secret_file_error(label, "cannot sync parent directory").into());
    }
    Ok(())
}

/// Removes raw protocol nonces, manager-computed SAS code, and secrets from a join request or
/// approval receipt JSON value. Emits `code_ready: bool` for open pending/confirming requests.
pub(crate) fn sanitize_join_receipt(mut value: Value) -> Value {
    if let Some(obj) = value.as_object_mut() {
        let has_code = obj
            .remove("code")
            .and_then(|v| v.as_str().map(|s| !s.is_empty()))
            .unwrap_or(false);
        let nonces_ready = obj.get("admin_nonce").and_then(Value::as_str).is_some()
            && obj.get("joiner_nonce").and_then(Value::as_str).is_some();
        for key in ["admin_nonce", "joiner_nonce", "commit", "secret", "link"] {
            obj.remove(key);
        }
        if matches!(
            obj.get("status").and_then(Value::as_str),
            Some("pending" | "confirming")
        ) {
            obj.insert(
                "code_ready".to_owned(),
                Value::Bool(has_code || nonces_ready),
            );
        }
    }
    value
}

/// Sanitizes the `{"requests": [...]}` payload returned by `client pending-joins`.
pub(crate) fn sanitize_pending_joins(mut value: Value) -> Value {
    if let Some(requests) = value.get_mut("requests").and_then(Value::as_array_mut) {
        for request in requests.iter_mut() {
            let taken = std::mem::replace(request, Value::Null);
            *request = sanitize_join_receipt(taken);
        }
        return value;
    }
    if let Some(requests) = value.as_array_mut() {
        for request in requests.iter_mut() {
            let taken = std::mem::replace(request, Value::Null);
            *request = sanitize_join_receipt(taken);
        }
        return value;
    }
    sanitize_join_receipt(value)
}

/// Builds a sanitized, non-blocking confirmation challenge receipt for `client confirm-join`.
/// Deliberately omits `admin_nonce`, `joiner_nonce`, `commit`, `code`, and any raw secret.
pub(crate) fn confirm_join_receipt(request: &Value) -> Value {
    json!({
        "join_id": request["join_id"],
        "invite_id": request["invite_id"],
        "network_id": request["network_id"],
        "device_id": request["device_id"],
        "kind": request["kind"],
        "name": request["name"],
        "status": request["status"],
        "admin_id": request["admin_id"],
        "expires_at_ms": request["expires_at_ms"],
        "code_ready": request.get("code").and_then(Value::as_str).is_some(),
    })
}

/// Removes the raw invitation link from a `node invite` receipt when saved to `--secret-output`.
pub(crate) fn sanitize_node_invite_receipt(mut value: Value) -> Value {
    if let Some(obj) = value.as_object_mut() {
        obj.remove("link");
        obj.remove("secret");
        obj.insert("secret_saved".to_owned(), Value::Bool(true));
    }
    value
}

/// Builds the single stable JSON response for `vibeface init --json` (both fresh and
/// already-initialized Nodes).
pub(crate) fn init_json_payload(disposition: &str, inspected: &Inspection) -> Value {
    let open = inspected.web_enabled.then(|| {
        if inspected.listen.ip().is_loopback() || inspected.listen.ip().is_unspecified() {
            format!("http://localhost:{}", inspected.listen.port())
        } else {
            inspected.public_url.clone()
        }
    });
    json!({
        "disposition": disposition,
        "device_id": inspected.device_id,
        "data_dir": inspected.data_dir,
        "status": inspected.status,
        "listen": inspected.listen,
        "local_listen": inspected.local_listen,
        "public_url": inspected.public_url,
        "open": open,
        "web_enabled": inspected.web_enabled,
        "mesh": {
            "enabled": inspected.mesh.enabled,
            "network": inspected.mesh.network,
        },
    })
}

pub(crate) fn is_already_initialized_node(data_dir: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(data_dir) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return false;
    }
    [
        "identity.json",
        "config.json",
        "node.sqlite3",
        "data-epoch.json",
    ]
    .into_iter()
    .all(|name| {
        fs::symlink_metadata(data_dir.join(name)).is_ok_and(|meta| privatefs::is_plain_file(&meta))
    })
}

/// Match Core's HTTP endpoint validation before comparing canonical URLs. A relay
/// can have a path, but the public entry must be an origin.
fn init_endpoint(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

fn same_relay_url(stored: &str, requested: &str) -> bool {
    init_endpoint(stored)
        .zip(init_endpoint(requested))
        .is_some_and(|(stored, requested)| stored == requested)
}

// Distinguish a valid but superseded value from an unreadable or invalid input.
fn relay_token_match(existing: &Value, file: &Path) -> Option<bool> {
    let expected = existing.as_str()?;
    let raw = Zeroizing::new(fs::read_to_string(file).ok()?);
    let given = raw.trim();
    if expected.len() != 64 || given.len() != 64 || !given.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(
        given
            .bytes()
            .zip(expected.bytes())
            .fold(0_u8, |diff, (a, b)| diff | (a ^ b))
            == 0,
    )
}

fn same_relay_tokens(stored: &Value, req: &crate::Init) -> bool {
    // Core validates every file, assigning the last token to the first matching --relay.
    let mut matches = vec![true; req.relays.len()];
    for (named, file) in &req.relay_tokens {
        let Some(index) = req.relays.iter().position(|url| same_relay_url(url, named)) else {
            return false;
        };
        let Some(matching) = relay_token_match(&stored[index]["token"], file) else {
            return false;
        };
        matches[index] = matching;
    }
    matches.into_iter().all(|matching| matching)
}

fn same_provider_bin(stored: &Value, requested: &Path, path: Option<&std::ffi::OsStr>) -> bool {
    use vibeface_control::provider::{command_on_path, find_program};

    let Some(existing) = stored.as_str().map(Path::new) else {
        return false;
    };
    if existing == requested {
        return true;
    }
    // Core can expand a bare command to an absolute path outside the service's PATH.
    // A matching basename alone would silently accept a different installation.
    if !existing.is_absolute() || requested.file_name() != Some(requested.as_os_str()) {
        return false;
    }
    let Some(name) = requested.to_str() else {
        return false;
    };
    let dir = |key| {
        std::env::var_os(key)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let resolved = command_on_path(requested, path).or_else(|| {
        find_program(
            name,
            path,
            dir("HOME").or_else(|| dir("USERPROFILE")).as_deref(),
            dir("NVM_DIR").as_deref(),
            !cfg!(test),
        )
    });
    resolved.as_deref() == Some(existing)
}

/// Compare only explicit options. An omitted flag never changes an existing Node.
pub(crate) fn check_init_conflicts(data_dir: &Path, req: &crate::Init) -> Result<()> {
    let bytes = Zeroizing::new(
        privatefs::read_private_bounded(&data_dir.join("config.json"), 1024 * 1024, "node config")
            .context("cannot read existing node configuration")?,
    );
    let cfg: Value = serde_json::from_slice(&bytes).context("existing node config is damaged")?;
    let mut conflicts: Vec<&'static str> = Vec::new();

    if let Some(listen) = req.listen
        && cfg["listen"].as_str() != Some(&listen.to_string())
    {
        conflicts.push("--listen");
    }
    if let Some(local_listen) = req.local_listen
        && cfg["local_listen"].as_str() != Some(&local_listen.to_string())
    {
        conflicts.push("--local-listen");
    }
    if let Some(url) = &req.public_url {
        let matching = init_endpoint(url)
            .filter(|parsed| parsed.path() == "/")
            .zip(cfg["public_url"].as_str().and_then(init_endpoint))
            .is_some_and(|(requested, existing)| requested == existing);
        if !matching {
            conflicts.push("--public-url");
        }
    }
    if req.tls && cfg["tls"] != true {
        conflicts.push("--tls");
    }
    if req.no_web && cfg["web_enabled"] != false {
        conflicts.push("--no-web");
    }
    if !req.allowed_origins.is_empty()
        && json_str_list(&cfg["allowed_origins"]) != req.allowed_origins
    {
        conflicts.push("--allowed-origin");
    }
    if !req.roots.is_empty() {
        let requested_roots: Vec<PathBuf> = req
            .roots
            .iter()
            .map(|root| fs::canonicalize(root).unwrap_or_else(|_| root.clone()))
            .collect();
        let existing_roots: Vec<PathBuf> = cfg["roots"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(PathBuf::from))
            .collect();
        if existing_roots != requested_roots {
            conflicts.push("--root");
        }
    }
    if req.no_local_auto_access && cfg["local_auto_access"] != false {
        conflicts.push("--no-local-auto-access");
    }
    if req.allow_insecure_lan && cfg["allow_insecure_lan"] != true {
        conflicts.push("--allow-insecure-lan");
    }
    if let Some(provider) = req.manager {
        if cfg["manager"]["provider"].as_str() != Some(provider.name()) {
            conflicts.push("--manager");
        }
        if let Some(workspace) = &req.workspace {
            let resolved = fs::canonicalize(workspace).unwrap_or_else(|_| workspace.clone());
            if cfg["manager"]["workspace"].as_str().map(Path::new) != Some(resolved.as_path()) {
                conflicts.push("--workspace");
            }
        }
        if let Some(model) = &req.model
            && cfg["manager"]["model"].as_str() != Some(provider.configured_model(model))
        {
            conflicts.push("--model");
        }
    }
    // Initialization collects executable overrides into a map keyed by provider.
    let mut seen_bins = std::collections::HashSet::new();
    let search_path = std::env::var_os("PATH");
    if req.bins.iter().rev().any(|(provider, path)| {
        seen_bins.insert(provider.name())
            && !same_provider_bin(&cfg["bins"][provider.name()], path, search_path.as_deref())
    }) {
        conflicts.push("--bin");
    }
    if let Some(socket) = &req.codex_socket
        && cfg["providers"]["codex_app_server"]["socket"]
            .as_str()
            .map(Path::new)
            != Some(socket.as_path())
    {
        conflicts.push("--codex-socket");
    }
    if !req.relays.is_empty() {
        let existing_relays: Vec<String> = cfg["network"]["relays"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry["url"].as_str().map(str::to_owned))
            .collect();
        if existing_relays.len() != req.relays.len()
            || !existing_relays
                .iter()
                .zip(&req.relays)
                .all(|(a, b)| same_relay_url(a, b))
        {
            conflicts.push("--relay");
        }
    }
    if !req.relay_tokens.is_empty() && !same_relay_tokens(&cfg["network"]["relays"], req) {
        conflicts.push("--relay-token");
    }
    if let Some(addr) = req.relay_listen
        && cfg["network"]["relay_listen"].as_str() != Some(&addr.to_string())
    {
        conflicts.push("--relay-listen");
    }
    if let Some(url) = &req.relay_url
        && !cfg["network"]["relay_url"]
            .as_str()
            .is_some_and(|stored| same_relay_url(stored, url))
    {
        conflicts.push("--relay-url");
    }
    if let Some(file) = &req.relay_operator_token
        && relay_token_match(&cfg["network"]["relay_operator_token"], file) != Some(true)
    {
        conflicts.push("--relay-operator-token");
    }
    if req.relay_open && cfg["network"]["relay_open"] != true {
        conflicts.push("--relay-open");
    }
    if let Some(rate) = req.relay_rate
        && cfg["network"]["relay_rate"].as_u64() != Some(u64::from(rate.get()))
    {
        conflicts.push("--relay-rate");
    }
    if let Some(max) = req.relay_max_clients
        && cfg["network"]["relay_max_clients"].as_u64() != Some(max.get() as u64)
    {
        conflicts.push("--relay-max-clients");
    }
    if let Some(max) = req.relay_max_clients_per_ip
        && cfg["network"]["relay_max_clients_per_ip"].as_u64() != Some(max.get() as u64)
    {
        conflicts.push("--relay-max-clients-per-ip");
    }
    if req.forward_any && cfg["forwarding"]["any"] != true {
        conflicts.push("--forward-any");
    }
    if let Some(n) = req.forward_sessions
        && cfg["forwarding"]["sessions"].as_u64() != Some(n as u64)
    {
        conflicts.push("--forward-sessions");
    }
    if let Some(n) = req.forward_queue
        && cfg["forwarding"]["queue"].as_u64() != Some(n as u64)
    {
        conflicts.push("--forward-queue");
    }
    if let Some(rate) = req.forward_rate
        && cfg["forwarding"]["rate"].as_u64() != Some(u64::from(rate.get()))
    {
        conflicts.push("--forward-rate");
    }
    if let Some(per_ip) = req.forward_per_ip
        && cfg["forwarding"]["per_ip"].as_u64() != Some(per_ip.get() as u64)
    {
        conflicts.push("--forward-per-ip");
    }
    if !req.trusted_proxies.is_empty() {
        let requested: Vec<String> = req
            .trusted_proxies
            .iter()
            .map(ToString::to_string)
            .collect();
        if json_str_list(&cfg["forwarding"]["trusted_proxies"]) != requested {
            conflicts.push("--trusted-proxy");
        }
    }
    if req.no_mesh && cfg["network"]["mesh"]["enabled"] != false {
        conflicts.push("--no-mesh");
    }
    if let Some(network) = &req.mesh_network
        && cfg["network"]["mesh"]["network"].as_str() != Some(network.as_str())
    {
        conflicts.push("--mesh-network");
    }
    if !req.bootstrap.is_empty()
        && json_str_list(&cfg["network"]["mesh"]["bootstrap"]) != req.bootstrap
    {
        conflicts.push("--bootstrap");
    }

    if !conflicts.is_empty() {
        return Err(MachineError::init_config_conflict(&conflicts).into());
    }
    Ok(())
}

fn json_str_list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

pub(crate) fn ensure_valid_join_name(name: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty()
            && name.chars().count() <= 128
            && !name.chars().any(char::is_control),
        "device name must be nonempty text up to 128 characters on one line"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use vibeface_control::inspection::{MeshStatus, NodeStatus};

    fn test_dir(label: &str) -> Result<PathBuf> {
        let dir = std::env::temp_dir().join(format!("vf-onboard-{label}-{}", uuid::Uuid::new_v4()));
        privatefs::create_dir(&dir)?;
        Ok(dir)
    }

    #[test]
    fn interrupted_write_receipt_retains_the_generated_reference_and_target() {
        let call_ref = uuid::Uuid::new_v4().to_string();
        let target_node = "a".repeat(64);
        let error =
            anyhow::Error::new(vibeface_protocol::OutcomeUnknown("private response".into()))
                .context(WriteRequest {
                    method: "bot_send",
                    call_ref: call_ref.clone(),
                    target_node: target_node.clone(),
                });
        let payload = json_error_payload(&error);
        assert_eq!(payload["error"]["code"], "outcome_unknown");
        assert_eq!(payload["error"]["call_ref"], call_ref);
        assert_eq!(payload["error"]["target_node"], target_node);
        assert_eq!(payload["error"]["method"], "bot_send");
        assert!(!payload.to_string().contains("private response"));
    }

    #[test]
    fn machine_error_does_not_report_an_unconfirmed_write_as_refused() {
        let error: anyhow::Error = vibeface_protocol::OutcomeUnknown("unconfirmed".into()).into();
        let payload = json_error_payload(&error);
        assert_eq!(payload["error"]["code"], "outcome_unknown");
        assert_eq!(payload["ok"], false);
        assert!(payload["error"]["action"].is_string());
    }

    #[test]
    fn private_passphrase_file_accepts_private_and_rejects_unsafe_inputs() -> Result<()> {
        let dir = test_dir("passphrase")?;
        let secret_name = "super-secret-path-token-xyz";
        let secret_val = "correct-horse-battery-staple";
        let good = dir.join(secret_name);
        write_new_private_secret(&good, secret_val, "test passphrase file")?;
        let read = read_private_passphrase_file(&good, "client key passphrase file")?;
        assert_eq!(read.as_str(), secret_val);

        // Missing file must not echo path
        let missing = dir.join("missing-secret-dir-token");
        let err = read_private_passphrase_file(&missing, "client key passphrase file")
            .err()
            .expect("missing file must fail");
        let err_json = json_error_payload(&err);
        let serialized = serde_json::to_string(&err_json)?;
        assert_eq!(err_json["ok"], false);
        assert_eq!(err_json["error"]["code"], "secret_file_error");
        assert!(!serialized.contains("missing-secret-dir-token"));

        // Short passphrase must fail without echoing passphrase or path
        let short = dir.join("short-secret-file");
        write_new_private_secret(&short, "too-short", "test")?;
        let err = read_private_passphrase_file(&short, "client key passphrase file")
            .err()
            .expect("short passphrase must fail");
        let serialized = serde_json::to_string(&json_error_payload(&err))?;
        assert!(!serialized.contains("too-short"));
        assert!(!serialized.contains("short-secret-file"));

        // Multi-line passphrase must fail without echoing contents
        let multi = dir.join("multi-secret-file");
        privatefs::create_durable(&multi, b"first-line-secret\nsecond-line-secret\n")?;
        let err = read_private_passphrase_file(&multi, "client key passphrase file")
            .err()
            .expect("multiline passphrase must fail");
        let serialized = serde_json::to_string(&json_error_payload(&err))?;
        assert!(!serialized.contains("first-line-secret"));
        assert!(!serialized.contains("second-line-secret"));

        // World-readable file must be rejected on Unix
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let wide = dir.join("wide-secret-file");
            write_new_private_secret(&wide, secret_val, "test")?;
            fs::set_permissions(&wide, fs::Permissions::from_mode(0o644))?;
            let err = read_private_passphrase_file(&wide, "client key passphrase file")
                .err()
                .expect("world-readable file must fail");
            let serialized = serde_json::to_string(&json_error_payload(&err))?;
            assert!(!serialized.contains("wide-secret-file"));
            assert!(!serialized.contains(secret_val));

            // Symlink must be rejected without leaking target path
            let link = dir.join("link-secret-file");
            std::os::unix::fs::symlink(&good, &link)?;
            let err = read_private_passphrase_file(&link, "client key passphrase file")
                .err()
                .expect("symlink file must fail");
            let serialized = serde_json::to_string(&json_error_payload(&err))?;
            assert!(!serialized.contains("link-secret-file"));
            assert!(!serialized.contains(secret_name));
            assert!(!serialized.contains(secret_val));
        }

        fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn write_new_private_secret_creates_0600_and_refuses_overwrite_or_symlink() -> Result<()> {
        let dir = test_dir("write-secret")?;
        let out = dir.join("invite.secret");
        write_new_private_secret(&out, "vibeface1fixturetoken", "secret output file")?;
        assert_eq!(fs::read_to_string(&out)?, "vibeface1fixturetoken\n");
        assert!(privatefs::is_private(&out)?);

        // Second write to same path must fail closed without overwriting or leaking path/secret
        let err = write_new_private_secret(&out, "vibeface1secondtoken", "secret output file")
            .unwrap_err();
        let serialized = serde_json::to_string(&json_error_payload(&err))?;
        assert!(!serialized.contains("invite.secret"));
        assert!(!serialized.contains("vibeface1secondtoken"));
        assert_eq!(fs::read_to_string(&out)?, "vibeface1fixturetoken\n");

        // Symlink destination (even dangling) must fail closed
        #[cfg(unix)]
        {
            let dangling = dir.join("dangling-secret-link");
            std::os::unix::fs::symlink(dir.join("nowhere"), &dangling)?;
            let err =
                write_new_private_secret(&dangling, "vibeface1thirdtoken", "secret output file")
                    .unwrap_err();
            let serialized = serde_json::to_string(&json_error_payload(&err))?;
            assert!(!serialized.contains("dangling-secret-link"));
            assert!(!serialized.contains("vibeface1thirdtoken"));
        }

        fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn code_file_and_invite_validation_never_leak_secrets() -> Result<()> {
        let dir = test_dir("code-and-invite")?;
        let code_path = dir.join("sas-code-secret");
        write_new_private_secret(&code_path, "482-917", "approval code file")?;
        let code = read_private_code_file(&code_path)?;
        assert_eq!(code.as_str(), "482-917");

        // Reject argv invite in machine mode without echoing invite
        let err = read_bounded_invite("vibeface1supersecretinvite".to_owned(), false).unwrap_err();
        let payload = json_error_payload(&err);
        let serialized = serde_json::to_string(&payload)?;
        assert_eq!(payload["error"]["code"], "invite_in_argv_forbidden");
        assert!(!serialized.contains("supersecretinvite"));

        // Allow argv invite in human mode
        let ok = read_bounded_invite("  vibeface1humaninvite\n".to_owned(), true)?;
        assert_eq!(ok.as_str(), "vibeface1humaninvite");

        // Reject control chars / oversized invite without echoing
        let err = validate_bounded_invite("vibeface1secret\nsecond").unwrap_err();
        assert!(!serde_json::to_string(&json_error_payload(&err))?.contains("vibeface1secret"));
        let err = validate_bounded_invite(&"a".repeat(MAX_INVITE_BYTES + 1)).unwrap_err();
        assert_eq!(json_error_payload(&err)["error"]["code"], "invalid_invite");

        fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn recovery_password_and_error_redaction_fail_closed() {
        let err = read_recovery_password(None, None, "recovery password", true, false)
            .err()
            .expect("missing recovery password must fail");
        let payload = json_error_payload(&err);
        assert_eq!(payload["ok"], false);
        assert_eq!(payload["error"]["code"], "missing_recovery_password");
        assert!(payload["error"]["action"].as_str().is_some());

        let sanitized = sanitize_error_message(
            "failed at url=https://secret.example.com/token?x=1 with invite=vibeface1abcdef and short code 123-456 and code 654321",
        );
        assert!(!sanitized.contains("secret.example.com"));
        assert!(!sanitized.contains("vibeface1abcdef"));
        assert!(!sanitized.contains("123-456"));
        assert!(!sanitized.contains("654321"));
        assert!(sanitized.contains("<redacted-url>"));
        assert!(sanitized.contains("<redacted-invite>"));
        assert!(sanitized.contains("<redacted-code>"));
    }

    #[test]
    fn receipt_sanitizers_strip_raw_nonces_and_invite_links() {
        let raw_join = json!({
            "join_id": "j1",
            "invite_id": "j1",
            "network_id": "n1",
            "device_id": "d1",
            "kind": "node",
            "name": "worker",
            "status": "confirming",
            "admin_id": "a1",
            "admin_nonce": "secret-admin-nonce",
            "joiner_nonce": "secret-joiner-nonce",
            "commit": "secret-commit",
            "expires_at_ms": 123456,
            "code": "123-456",
        });
        let confirm = confirm_join_receipt(&raw_join);
        assert_eq!(confirm["join_id"], "j1");
        assert_eq!(confirm["status"], "confirming");
        assert_eq!(confirm["code_ready"], true);
        for secret_field in [
            "admin_nonce",
            "joiner_nonce",
            "commit",
            "code",
            "secret",
            "link",
        ] {
            assert!(confirm.get(secret_field).is_none(), "leaked {secret_field}");
        }

        let approved = sanitize_join_receipt(raw_join.clone());
        assert_eq!(approved["code_ready"], true);
        for secret_field in [
            "admin_nonce",
            "joiner_nonce",
            "commit",
            "code",
            "secret",
            "link",
        ] {
            assert!(
                approved.get(secret_field).is_none(),
                "leaked {secret_field}"
            );
        }

        let pending_list = sanitize_pending_joins(json!({
            "requests": [
                raw_join,
                {
                    "join_id": "j2",
                    "status": "pending",
                    "commit": "secret-commit-2",
                    "admin_nonce": null,
                    "joiner_nonce": null
                }
            ]
        }));
        let items = pending_list["requests"].as_array().expect("requests array");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["code_ready"], true);
        assert_eq!(items[1]["code_ready"], false);
        for item in items {
            for secret_field in [
                "admin_nonce",
                "joiner_nonce",
                "commit",
                "code",
                "secret",
                "link",
            ] {
                assert!(item.get(secret_field).is_none(), "leaked {secret_field}");
            }
        }

        let node_invite = sanitize_node_invite_receipt(json!({
            "join_id": "j2",
            "link": "vibeface1rawsecret",
            "entry": "vibeface://node/abc",
            "expires_at_ms": 999999,
            "single_use": true,
            "expires_in_seconds": 600,
        }));
        assert!(node_invite.get("link").is_none());
        assert_eq!(node_invite["secret_saved"], true);
        assert_eq!(node_invite["join_id"], "j2");
    }

    #[test]
    fn init_json_payload_is_stable_across_dispositions() -> Result<()> {
        let inspected = Inspection {
            status: NodeStatus::Stopped,
            device_id: "a".repeat(64),
            data_dir: PathBuf::from("/tmp/node1"),
            maintenance_socket: PathBuf::from("/tmp/node1/m.sock"),
            listen: "127.0.0.1:4790".parse()?,
            local_listen: "127.0.0.1:4791".parse()?,
            public_url: "http://127.0.0.1:4790".into(),
            web_enabled: false,
            http_enabled: false,
            version: None,
            write_state: None,
            mesh: MeshStatus {
                enabled: false,
                network: "vibeface".into(),
                records: None,
                neighbors: None,
            },
            peers: None,
            core_version: "0.0.1-test".into(),
            error: Some("stopped".into()),
        };
        let fresh = init_json_payload("initialized", &inspected);
        let existing = init_json_payload("already_initialized", &inspected);
        assert_eq!(fresh["disposition"], "initialized");
        assert_eq!(existing["disposition"], "already_initialized");
        assert_eq!(fresh["device_id"], existing["device_id"]);
        assert_eq!(fresh["listen"], "127.0.0.1:4790");
        assert_eq!(fresh["local_listen"], "127.0.0.1:4791");
        assert_eq!(fresh["public_url"], "http://127.0.0.1:4790");
        assert!(fresh["open"].is_null());
        assert_eq!(fresh["web_enabled"], false);
        assert_eq!(fresh["mesh"]["enabled"], false);
        Ok(())
    }

    #[test]
    fn reinitialization_requires_an_http_origin_even_when_the_host_matches() -> Result<()> {
        let dir = test_dir("public-url-check")?;
        let cfg = json!({"public_url":"https://node.example"});
        privatefs::create_durable(&dir.join("config.json"), &serde_json::to_vec(&cfg)?)?;
        let check = |url: &str| {
            check_init_conflicts(
                &dir,
                &crate::Init {
                    public_url: Some(url.to_owned()),
                    ..Default::default()
                },
            )
        };
        check("https://NODE.example:443/")?;
        for invalid in [
            "https://node.example/path",
            "https://node.example/?query",
            "https://node.example/#fragment",
            "https://sample@node.example/",
            "https://node.example:444/",
            "http://node.example/",
        ] {
            let error = json_error_payload(&check(invalid).unwrap_err());
            assert_eq!(error["error"]["code"], "init_config_conflict");
            assert!(!error.to_string().contains("node.example"));
        }
        assert!(same_relay_url(
            "https://relay.example",
            "https://relay.example/"
        ));
        assert!(!same_relay_url(
            "https://relay.example",
            "https://relay.example/path"
        ));
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn reinitialization_compares_tokens_without_disclosing_either_value() -> Result<()> {
        let dir = test_dir("relay-token-check")?;
        let file = dir.join("relay");
        let configured = "a".repeat(64);
        let replacement = "b".repeat(64);
        let url = "https://relay.example".to_owned();
        let cfg = json!({"network":{"relays":[{"url":url,"token":configured}],"relay_operator_token":configured}});
        privatefs::create_durable(&dir.join("config.json"), &serde_json::to_vec(&cfg)?)?;
        privatefs::create_durable(&file, format!("{configured}\n").as_bytes())?;
        let req = crate::Init {
            relays: vec![url.clone()],
            relay_tokens: vec![(format!("{url}/"), file.clone())],
            relay_operator_token: Some(file.clone()),
            ..Default::default()
        };
        check_init_conflicts(&dir, &req)?;
        privatefs::write_atomic(&file, replacement.as_bytes())?;
        let err = check_init_conflicts(&dir, &req).unwrap_err();
        let reply = json_error_payload(&err).to_string();
        assert!(reply.contains("init_config_conflict"));
        assert!(reply.contains("--relay-operator-token") && reply.contains("--relay-token"));
        assert!(!reply.contains(&configured) && !reply.contains(&replacement));
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn reinitialization_prefers_a_later_exact_command_over_an_earlier_alias() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = test_dir("command-precedence")?;
        let early = dir.join("early");
        let late = dir.join("late");
        let alias = early.join("cursor-agent");
        let exact = late.join("agent");
        for file in [&alias, &exact] {
            fs::create_dir(file.parent().unwrap())?;
            fs::write(file, "#!/bin/sh\nexit 1\n")?;
            fs::set_permissions(file, fs::Permissions::from_mode(0o700))?;
        }
        let path = std::env::join_paths([early, late])?;
        let name = Path::new("agent");
        assert!(!same_provider_bin(&json!(alias), name, Some(&path)));
        assert!(same_provider_bin(&json!(exact), name, Some(&path)));
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn reinitialization_uses_the_configured_model_for_each_provider() -> Result<()> {
        use vibeface_control::provider::Provider;
        let dir = test_dir("model-defaults")?;
        for (provider, requested, saved) in [
            (Provider::Codex, "auto", ""),
            (Provider::Claude, "auto", ""),
            (Provider::Antigravity, "auto", ""),
            (Provider::Pi, "auto", ""),
            (Provider::Opencode, "auto", "auto"),
            (Provider::Cursor, "", "auto"),
            (Provider::Codex, "chosen", "chosen"),
        ] {
            let cfg = json!({"manager":{"provider":provider.name(), "model":saved}});
            privatefs::write_atomic(&dir.join("config.json"), &serde_json::to_vec(&cfg)?)?;
            let mut req = crate::Init {
                manager: Some(provider),
                model: Some(requested.to_owned()),
                ..Default::default()
            };
            check_init_conflicts(&dir, &req)?;
            req.model = Some("other".into());
            let error = json_error_payload(&check_init_conflicts(&dir, &req).unwrap_err());
            assert_eq!(error["error"]["code"], "init_config_conflict");
            assert!(!error.to_string().contains("other"));
        }
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn reinitialization_checks_the_last_override_and_validates_every_token_file() -> Result<()> {
        use vibeface_control::provider::Provider;
        let dir = test_dir("init-overrides")?;
        let first = dir.join("first");
        let last = dir.join("last");
        let url = "https://relay.example";
        let cfg = json!({
            "network":{"relays":[{"url":url,"token":"b".repeat(64)}]},
            "bins":{"codex":last}
        });
        privatefs::create_durable(&dir.join("config.json"), &serde_json::to_vec(&cfg)?)?;
        privatefs::create_durable(&first, "a".repeat(64).as_bytes())?;
        privatefs::create_durable(&last, "b".repeat(64).as_bytes())?;
        let mut req = crate::Init {
            relays: vec![url.to_owned()],
            relay_tokens: vec![
                (format!("{url}/"), first.clone()),
                (url.to_owned(), last.clone()),
            ],
            bins: vec![
                (Provider::Codex, first.clone()),
                (Provider::Codex, last.clone()),
            ],
            ..Default::default()
        };
        check_init_conflicts(&dir, &req)?;
        req.bins.reverse();
        assert!(check_init_conflicts(&dir, &req).is_err());
        req.bins.reverse();
        req.relay_tokens.reverse();
        assert!(check_init_conflicts(&dir, &req).is_err());
        req.relay_tokens.reverse();
        req.relays.clear();
        assert!(check_init_conflicts(&dir, &req).is_err());
        req.relays.push(url.to_owned());
        privatefs::write_atomic(&first, "g".repeat(64).as_bytes())?;
        assert!(check_init_conflicts(&dir, &req).is_err());
        fs::remove_file(first)?;
        assert!(check_init_conflicts(&dir, &req).is_err());
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn already_initialized_requires_data_epoch_and_rejects_conflicting_flags() -> Result<()> {
        let dir = test_dir("init-check")?;
        privatefs::create_durable(&dir.join("identity.json"), b"{}")?;
        privatefs::create_durable(
            &dir.join("config.json"),
            serde_json::to_vec(&json!({
                "listen": "127.0.0.1:4790",
                "local_listen": "127.0.0.1:4791",
                "public_url": "http://127.0.0.1:4790",
                "tls": false,
                "web_enabled": true,
                "allowed_origins": [],
                "allow_insecure_lan": false,
                "local_auto_access": true,
                "roots": [],
                "network": {
                    "relays": [],
                    "mesh": {
                        "enabled": true,
                        "network": "vibeface",
                        "bootstrap": []
                    }
                },
                "forwarding": {
                    "any": false,
                    "sessions": 256,
                    "queue": 0,
                    "trusted_proxies": []
                }
            }))?
            .as_slice(),
        )?;
        // Half-initialized (missing node.sqlite3 and data-epoch.json) must return false
        assert!(!is_already_initialized_node(&dir));
        privatefs::create_durable(&dir.join("node.sqlite3"), b"")?;
        assert!(!is_already_initialized_node(&dir));
        privatefs::create_durable(&dir.join("data-epoch.json"), b"{\"data_epoch\":1}")?;
        assert!(is_already_initialized_node(&dir));

        // Bare re-run and identical-flag re-run succeed
        check_init_conflicts(&dir, &crate::Init::default())?;
        check_init_conflicts(
            &dir,
            &crate::Init {
                listen: Some("127.0.0.1:4790".parse()?),
                local_listen: Some("127.0.0.1:4791".parse()?),
                ..crate::Init::default()
            },
        )?;

        // Conflicting flags fail closed with init_config_conflict without leaking values
        let err = check_init_conflicts(
            &dir,
            &crate::Init {
                listen: Some("127.0.0.1:9999".parse()?),
                no_web: true,
                no_mesh: true,
                roots: vec![dir.clone()],
                ..crate::Init::default()
            },
        )
        .unwrap_err();
        let payload = json_error_payload(&err);
        assert_eq!(payload["error"]["code"], "init_config_conflict");
        let msg = payload["error"]["message"].as_str().unwrap_or_default();
        assert!(msg.contains("--listen"));
        assert!(msg.contains("--no-web"));
        assert!(msg.contains("--no-mesh"));
        assert!(msg.contains("--root"));
        assert!(!msg.contains(&dir.display().to_string()));

        // missing_passphrase must not recommend raw VIBEFACE_CLIENT_PASSPHRASE env var
        let missing = json_error_payload(&MachineError::missing_passphrase().into());
        let action = missing["error"]["action"].as_str().unwrap_or_default();
        assert!(action.contains("--passphrase-file"));
        assert!(action.contains("--passphrase-fd"));
        assert!(!action.contains("VIBEFACE_CLIENT_PASSPHRASE,"));
        assert!(!action.ends_with("VIBEFACE_CLIENT_PASSPHRASE"));

        let join_channel =
            json_error_payload(&MachineError::non_interactive_join_requires_code_channel().into());
        assert_eq!(join_channel["error"]["code"], "missing_code_channel");
        assert!(
            join_channel["error"]["action"]
                .as_str()
                .unwrap_or_default()
                .contains("--code-output")
        );

        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
