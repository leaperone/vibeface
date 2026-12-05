//! OSC 7501 terminal observation helpers shared by `vibeface report` and `vibeface watch`.

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use std::path::Path;
use vibeface_control::osc7501::{
    self, BlockKind, MAX_APP_BYTES, Osc7501Frame, ProgramState, ProgramStatus, TerminalStatusReport,
};
use vibeface_control::provider::Provider as WireProvider;

pub const OBSERVATIONS_STATUS_PATH: &str = "/api/observations/status";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum Provider {
    #[default]
    Codex,
    Cursor,
    Claude,
    Pi,
    Opencode,
    Antigravity,
}

impl From<Provider> for WireProvider {
    fn from(provider: Provider) -> Self {
        match provider {
            Provider::Codex => Self::Codex,
            Provider::Cursor => Self::Cursor,
            Provider::Claude => Self::Claude,
            Provider::Pi => Self::Pi,
            Provider::Opencode => Self::Opencode,
            Provider::Antigravity => Self::Antigravity,
        }
    }
}

impl Provider {
    pub fn name(self) -> &'static str {
        WireProvider::from(self).name()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ReportState {
    Idle,
    Working,
    Blocked,
    Done,
    Error,
    Clear,
}

impl From<ReportState> for ProgramState {
    fn from(value: ReportState) -> Self {
        match value {
            ReportState::Idle => Self::Idle,
            ReportState::Working => Self::Working,
            ReportState::Blocked => Self::Blocked,
            ReportState::Done => Self::Done,
            ReportState::Error => Self::Error,
            ReportState::Clear => Self::Clear,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ReportBlockKind {
    Permission,
    Question,
    Auth,
}

impl From<ReportBlockKind> for BlockKind {
    fn from(value: ReportBlockKind) -> Self {
        match value {
            ReportBlockKind::Permission => Self::Permission,
            ReportBlockKind::Question => Self::Question,
            ReportBlockKind::Auth => Self::Auth,
        }
    }
}

/// Parses either a raw OSC 7501 payload (`state=done:app=claude`) or a full escape sequence
/// (`\x1b]7501;state=done:app=claude\x1b\\` or BEL-terminated).
pub fn parse_osc_input(raw: &str) -> Result<ProgramStatus> {
    let trimmed = raw.trim();
    if trimmed.starts_with("\x1b]7501;") && trimmed.len() > osc7501::MAX_SEQUENCE_BYTES {
        bail!(
            "OSC 7501 sequence exceeds {} bytes",
            osc7501::MAX_SEQUENCE_BYTES
        );
    }
    let payload = if let Some(rest) = trimmed.strip_prefix("\x1b]7501;") {
        rest.strip_suffix("\x1b\\")
            .or_else(|| rest.strip_suffix('\x07'))
            .unwrap_or(rest)
    } else if let Some(rest) = trimmed.strip_prefix("7501;") {
        rest
    } else {
        trimmed
    };
    match osc7501::parse_payload(payload) {
        Some(Osc7501Frame::Status(status)) => Ok(status),
        Some(Osc7501Frame::Query) => bail!("OSC 7501 capability query (`?`) is not a status"),
        None => bail!("invalid OSC 7501 status payload"),
    }
}

/// Parses `--stdin` input for `vibeface report`: accepts either a JSON `TerminalStatusReport`
/// or a raw OSC 7501 status payload/sequence.
pub fn parse_stdin_report(
    bytes: &[u8],
    fallback_session_id: impl FnOnce() -> String,
    fallback_cwd: impl FnOnce() -> String,
) -> Result<TerminalStatusReport> {
    let text = std::str::from_utf8(bytes).context("stdin must be UTF-8")?;
    let trimmed = text.trim();
    if trimmed.starts_with('{') {
        let report: TerminalStatusReport =
            serde_json::from_str(trimmed).context("invalid terminal status JSON")?;
        report.validate()?;
        return Ok(report);
    }
    let status = parse_osc_input(trimmed)?;
    let report = TerminalStatusReport {
        session_id: fallback_session_id(),
        turn_id: None,
        cwd: fallback_cwd(),
        repo: None,
        git_branch: None,
        git_head: None,
        pid: None,
        ts_ms: 0,
        test: false,
        status,
    };
    report.validate()?;
    Ok(report)
}

/// Picks a stable terminal session identifier from standard terminal environment variables when
/// `--session-id` is omitted.
pub fn default_session_id() -> String {
    for key in [
        "VIBEFACE_TERMINAL_SESSION",
        "REX_BLOCK",
        "TERM_SESSION_ID",
        "TMUX_PANE",
        "KITTY_WINDOW_ID",
        "WEZTERM_PANE",
    ] {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                let id = format!("term:{trimmed}");
                return id.chars().take(256).collect();
            }
        }
    }
    format!("term-{}", uuid::Uuid::new_v4())
}

/// Derives a valid OSC 7501 `app` token from a command binary path (e.g. `/usr/local/bin/claude`
/// -> `claude`), returning `None` if the basename cannot fit the protocol's ASCII app constraints.
pub fn infer_app_from_command(program: &str) -> Option<String> {
    let stem = Path::new(program)
        .file_stem()
        .and_then(|value| value.to_str())?
        .trim()
        .to_ascii_lowercase();
    if stem.is_empty() || stem.len() > MAX_APP_BYTES {
        return None;
    }
    if stem
        .bytes()
        .all(|b| (0x21..=0x7e).contains(&b) && b != b':' && b != b';')
    {
        Some(stem)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_raw_osc_payload_and_full_escape_sequence() -> Result<()> {
        let from_payload =
            parse_osc_input("state=blocked:kind=permission:app=claude:msg=cnVuPw==")?;
        assert_eq!(from_payload.state, ProgramState::Blocked);
        assert_eq!(from_payload.kind, Some(BlockKind::Permission));
        assert_eq!(from_payload.app.as_deref(), Some("claude"));
        assert_eq!(from_payload.msg.as_deref(), Some("run?"));

        let from_seq = parse_osc_input("\x1b]7501;state=done:app=codex\x1b\\")?;
        assert_eq!(from_seq.state, ProgramState::Done);
        assert_eq!(from_seq.app.as_deref(), Some("codex"));

        assert!(parse_osc_input("?").is_err());
        assert!(parse_osc_input("app=claude").is_err());
        Ok(())
    }

    #[test]
    fn stdin_accepts_json_or_raw_osc_payload() -> Result<()> {
        let json_report = parse_stdin_report(
            br#"{"session_id":"rex-1","cwd":"/repo","status":{"state":"done","app":"claude","msg":"ok"}}"#,
            || "fallback".into(),
            || "/fallback".into(),
        )?;
        assert_eq!(json_report.session_id, "rex-1");
        assert_eq!(json_report.status.state, ProgramState::Done);

        let osc_report = parse_stdin_report(
            b"state=error:app=pi:msg=ZmFpbGVk",
            || "term:pane-9".into(),
            || "/work".into(),
        )?;
        assert_eq!(osc_report.session_id, "term:pane-9");
        assert_eq!(osc_report.cwd, "/work");
        assert_eq!(osc_report.status.state, ProgramState::Error);
        assert_eq!(osc_report.status.msg.as_deref(), Some("failed"));
        Ok(())
    }

    #[test]
    fn infers_sanitized_app_from_command_path() {
        assert_eq!(
            infer_app_from_command("/opt/homebrew/bin/claude"),
            Some("claude".into())
        );
        assert_eq!(infer_app_from_command("codex.exe"), Some("codex".into()));
        assert_eq!(infer_app_from_command("a:b"), None);
    }
}
