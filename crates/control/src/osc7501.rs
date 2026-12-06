//! OSC 7501 (Program Status Protocol) parser, validator, formatter, and PTY stream scanner.
//!
//! Wire format: `ESC ] 7501 ; key=value:key=value ST` where `ST` is `ESC \` or `BEL` (`0x07`).
//! Query format: `ESC ] 7501 ; ? ST`.
//!
//! Hard limits enforced per spec (any violation discards the entire report):
//! - Total sequence length: 4,096 bytes
//! - `msg` decoded UTF-8 length: 2,048 bytes
//! - `title` decoded UTF-8 length: 192 bytes
//! - `app` length: 32 bytes
//! - `id` length: 128 bytes total across at most 8 `/`-separated segments of at most 32 bytes each.

use crate::provider::Provider;
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MAX_SEQUENCE_BYTES: usize = 4096;
pub const MAX_MSG_BYTES: usize = 2048;
pub const MAX_TITLE_BYTES: usize = 192;
pub const MAX_APP_BYTES: usize = 32;
pub const MAX_ID_BYTES: usize = 128;
pub const MAX_ID_SEGMENTS: usize = 8;
pub const MAX_ID_SEGMENT_BYTES: usize = 32;

/// Capability reply emitted when a child program probes OSC 7501 support with `ESC ] 7501 ; ? ST`.
pub const CAPABILITY_REPLY: &str =
    "\x1b]7501;states=idle,working,blocked,done,error,clear:kinds=permission,question,auth\x1b\\";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgramState {
    Idle,
    Working,
    Blocked,
    Done,
    Error,
    Clear,
}

impl ProgramState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Error => "error",
            Self::Clear => "clear",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "idle" => Some(Self::Idle),
            "working" => Some(Self::Working),
            "blocked" => Some(Self::Blocked),
            "done" => Some(Self::Done),
            "error" => Some(Self::Error),
            "clear" => Some(Self::Clear),
            _ => None,
        }
    }

    /// Ephemeral states describe active live tasks and clear automatically on prompt return,
    /// terminal reset, or process exit.
    pub const fn is_ephemeral(self) -> bool {
        matches!(self, Self::Working | Self::Blocked)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    Permission,
    Question,
    Auth,
}

impl BlockKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Auth => "auth",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "permission" => Some(Self::Permission),
            "question" => Some(Self::Question),
            "auth" => Some(Self::Auth),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgramStatus {
    pub state: ProgramState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<BlockKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg: Option<String>,
}

impl ProgramStatus {
    pub fn validate(&self) -> Result<()> {
        if self.kind.is_some() {
            ensure!(
                self.state == ProgramState::Blocked,
                "OSC 7501 `kind` is only valid when `state=blocked`"
            );
        }
        if let Some(progress) = self.progress {
            ensure!(
                matches!(self.state, ProgramState::Working | ProgramState::Blocked),
                "OSC 7501 `progress` is only valid when `state=working` or `state=blocked`"
            );
            ensure!(progress <= 100, "OSC 7501 `progress` must be 0..=100");
        }
        if let Some(id) = &self.id {
            validate_id(id)?;
        }
        if let Some(app) = &self.app {
            validate_app(app)?;
        }
        if let Some(title) = &self.title {
            ensure!(
                title.len() <= MAX_TITLE_BYTES,
                "OSC 7501 `title` exceeds {MAX_TITLE_BYTES} bytes"
            );
        }
        if let Some(msg) = &self.msg {
            ensure!(
                msg.len() <= MAX_MSG_BYTES,
                "OSC 7501 `msg` exceeds {MAX_MSG_BYTES} bytes"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Osc7501Frame {
    Status(ProgramStatus),
    Query,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScannerEvent {
    Status(ProgramStatus),
    Query,
    /// Terminal reset (`ESC c`) or shell prompt boundary (`OSC 133;A` / `OSC 133;D`), which
    /// clears ephemeral (`working` / `blocked`) states per spec.
    EphemeralClear,
}

/// Wire payload posted by `vibeface watch` or `vibeface report` (or OSC 7501-capable terminal
/// integrations) to local Node `POST /api/observations/status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalStatusReport {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default)]
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default)]
    pub ts_ms: i64,
    #[serde(default)]
    pub test: bool,
    pub status: ProgramStatus,
}

impl TerminalStatusReport {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.session_id.trim().is_empty() && self.session_id.len() <= 256,
            "session_id is required and must be at most 256 bytes"
        );
        if let Some(turn_id) = &self.turn_id {
            ensure!(turn_id.len() <= 256, "turn_id is too long");
        }
        ensure!(self.cwd.len() <= 4096, "cwd is too long");
        self.status.validate()
    }
}

/// Best-effort mapping from OSC 7501 `app` name to Vibeface's provider tag for observation routing.
pub fn infer_provider(app: Option<&str>) -> Provider {
    let Some(app) = app else {
        return Provider::Codex;
    };
    let normalized = app.trim().to_ascii_lowercase();
    if normalized == "claude"
        || normalized.starts_with("claude-")
        || normalized.starts_with("claude_")
    {
        Provider::Claude
    } else if normalized == "codex" || normalized.starts_with("codex-") {
        Provider::Codex
    } else if normalized == "pi" || normalized.starts_with("pi-") {
        Provider::Pi
    } else if normalized == "opencode" || normalized.starts_with("opencode-") {
        Provider::Opencode
    } else if normalized == "cursor" || normalized.starts_with("cursor-") || normalized == "agent" {
        Provider::Cursor
    } else if normalized == "antigravity"
        || normalized.starts_with("antigravity-")
        || normalized.starts_with("antigravity_")
        || normalized == "agy"
    {
        Provider::Antigravity
    } else {
        Provider::Codex
    }
}

fn validate_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty() && id.len() <= MAX_ID_BYTES,
        "OSC 7501 `id` must be 1..={MAX_ID_BYTES} bytes"
    );
    let segments: Vec<&str> = id.split('/').collect();
    ensure!(
        segments.len() <= MAX_ID_SEGMENTS,
        "OSC 7501 `id` exceeds {MAX_ID_SEGMENTS} segments"
    );
    for segment in segments {
        ensure!(
            !segment.is_empty() && segment.len() <= MAX_ID_SEGMENT_BYTES,
            "OSC 7501 `id` segment must be 1..={MAX_ID_SEGMENT_BYTES} bytes"
        );
        ensure!(
            segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-')),
            "OSC 7501 `id` contains invalid characters"
        );
    }
    Ok(())
}

pub fn validate_app(app: &str) -> Result<()> {
    ensure!(
        !app.is_empty() && app.len() <= MAX_APP_BYTES,
        "OSC 7501 `app` must be 1..={MAX_APP_BYTES} bytes"
    );
    ensure!(
        app.bytes()
            .all(|b| (0x21..=0x7e).contains(&b) && b != b':' && b != b';'),
        "OSC 7501 `app` contains invalid characters"
    );
    Ok(())
}

/// Parses an OSC 7501 payload (`key=value:...` or `?`), discarding the whole report on any
/// spec violation or hard-limit overflow.
pub fn parse_payload(payload: &str) -> Option<Osc7501Frame> {
    // Prefix `ESC ] 7501 ;` (7 bytes) + payload + minimum terminator BEL (1 byte) must fit 4096B.
    if payload.len() + 8 > MAX_SEQUENCE_BYTES {
        return None;
    }
    if payload == "?" {
        return Some(Osc7501Frame::Query);
    }
    if payload.is_empty() {
        return None;
    }

    let mut seen = BTreeSet::new();
    let mut state: Option<ProgramState> = None;
    let mut kind: Option<BlockKind> = None;
    let mut progress: Option<u8> = None;
    let mut id: Option<String> = None;
    let mut app: Option<String> = None;
    let mut title: Option<String> = None;
    let mut msg: Option<String> = None;

    for pair in payload.split(':') {
        let (key, value) = pair.split_once('=')?;
        if key.is_empty() || value.is_empty() || !seen.insert(key) {
            return None;
        }
        match key {
            "state" => {
                state = Some(ProgramState::parse(value)?);
            }
            "kind" => {
                kind = Some(BlockKind::parse(value)?);
            }
            "progress" => {
                if !value.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let parsed: u8 = value.parse().ok()?;
                if parsed > 100 {
                    return None;
                }
                progress = Some(parsed);
            }
            "id" => {
                validate_id(value).ok()?;
                id = Some(value.to_owned());
            }
            "app" => {
                validate_app(value).ok()?;
                app = Some(value.to_owned());
            }
            "title" => {
                let decoded = decode_base64_utf8(value, MAX_TITLE_BYTES)?;
                title = Some(decoded);
            }
            "msg" => {
                let decoded = decode_base64_utf8(value, MAX_MSG_BYTES)?;
                msg = Some(decoded);
            }
            _ => return None,
        }
    }

    let status = ProgramStatus {
        state: state?,
        kind,
        progress,
        id,
        app,
        title,
        msg,
    };
    status.validate().ok()?;
    Some(Osc7501Frame::Status(status))
}

/// Formats a validated `ProgramStatus` into an OSC 7501 payload (`key=value:...`).
pub fn format_payload(status: &ProgramStatus) -> Result<String> {
    status.validate()?;
    let mut parts = vec![format!("state={}", status.state.as_str())];
    if let Some(kind) = status.kind {
        parts.push(format!("kind={}", kind.as_str()));
    }
    if let Some(progress) = status.progress {
        parts.push(format!("progress={progress}"));
    }
    if let Some(id) = &status.id {
        parts.push(format!("id={id}"));
    }
    if let Some(app) = &status.app {
        parts.push(format!("app={app}"));
    }
    if let Some(title) = &status.title {
        parts.push(format!("title={}", encode_base64(title.as_bytes())));
    }
    if let Some(msg) = &status.msg {
        parts.push(format!("msg={}", encode_base64(msg.as_bytes())));
    }
    let payload = parts.join(":");
    // 7 bytes (`\x1b]7501;`) + payload + 2 bytes (`\x1b\\`)
    if payload.len() + 9 > MAX_SEQUENCE_BYTES {
        bail!("OSC 7501 sequence exceeds {MAX_SEQUENCE_BYTES} bytes");
    }
    Ok(payload)
}

/// Formats a validated `ProgramStatus` into a complete `ESC ] 7501 ; ... ESC \` escape sequence.
pub fn format_sequence(status: &ProgramStatus) -> Result<String> {
    let payload = format_payload(status)?;
    Ok(format!("\x1b]7501;{payload}\x1b\\"))
}

/// Incremental byte-stream scanner for PTY output. Detects OSC 7501 status frames, OSC 7501
/// capability queries, and terminal/shell prompt resets (`RIS` `ESC c`, `OSC 133;A/D`) without
/// buffering unbounded data or altering the passthrough byte stream.
#[derive(Debug, Default)]
pub struct Osc7501Scanner {
    mode: ScanMode,
    buf: Vec<u8>,
    probe_hold: Vec<u8>,
}

const QUERY_PREFIX: &[u8] = b"\x1b]7501;?";

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum ScanMode {
    #[default]
    Ground,
    Esc,
    Osc,
    OscEsc,
    OscOverflow,
    OscOverflowEsc,
}

impl Osc7501Scanner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<ScannerEvent> {
        let mut events = Vec::new();
        for &byte in bytes {
            self.step(byte, &mut events);
        }
        events
    }

    /// Scans `bytes` for OSC 7501 events while returning the passthrough bytes for the outer
    /// terminal, stripping only `ESC ] 7501 ; ? ST` capability queries that the wrapper answers
    /// directly (preventing duplicate replies when nested inside an OSC 7501-capable terminal).
    pub fn feed_passthrough(&mut self, bytes: &[u8]) -> (Vec<u8>, Vec<ScannerEvent>) {
        let mut passthrough = Vec::with_capacity(bytes.len());
        let mut events = Vec::new();
        for &byte in bytes {
            self.step(byte, &mut events);
            self.filter_probe_byte(byte, &mut passthrough);
        }
        (passthrough, events)
    }

    /// Flushes any trailing partial prefix bytes buffered by `feed_passthrough` on EOF.
    pub fn flush_passthrough(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.probe_hold)
    }

    fn filter_probe_byte(&mut self, byte: u8, out: &mut Vec<u8>) {
        let held = self.probe_hold.len();
        if held == 0 {
            if byte == 0x1b {
                self.probe_hold.push(byte);
            } else {
                out.push(byte);
            }
        } else if held < QUERY_PREFIX.len() {
            if byte == QUERY_PREFIX[held] {
                self.probe_hold.push(byte);
            } else {
                out.extend_from_slice(&self.probe_hold);
                self.probe_hold.clear();
                if byte == 0x1b {
                    self.probe_hold.push(byte);
                } else {
                    out.push(byte);
                }
            }
        } else if held == QUERY_PREFIX.len() {
            match byte {
                0x07 => self.probe_hold.clear(),
                0x1b => self.probe_hold.push(byte),
                _ => {
                    out.extend_from_slice(&self.probe_hold);
                    self.probe_hold.clear();
                    out.push(byte);
                }
            }
        } else {
            // `probe_hold` holds `\x1b]7501;?\x1b`.
            match byte {
                b'\\' => self.probe_hold.clear(),
                b']' => {
                    out.extend_from_slice(&self.probe_hold[..QUERY_PREFIX.len()]);
                    self.probe_hold.clear();
                    self.probe_hold.extend_from_slice(b"\x1b]");
                }
                0x1b => {
                    out.extend_from_slice(&self.probe_hold);
                    self.probe_hold.clear();
                    self.probe_hold.push(0x1b);
                }
                _ => {
                    out.extend_from_slice(&self.probe_hold);
                    self.probe_hold.clear();
                    out.push(byte);
                }
            }
        }
    }

    fn step(&mut self, byte: u8, events: &mut Vec<ScannerEvent>) {
        match self.mode {
            ScanMode::Ground => {
                if byte == 0x1b {
                    self.mode = ScanMode::Esc;
                }
            }
            ScanMode::Esc => match byte {
                b']' => {
                    self.buf.clear();
                    self.mode = ScanMode::Osc;
                }
                b'c' => {
                    // Full terminal reset (RIS).
                    events.push(ScannerEvent::EphemeralClear);
                    self.mode = ScanMode::Ground;
                }
                0x1b => {
                    self.mode = ScanMode::Esc;
                }
                _ => {
                    self.mode = ScanMode::Ground;
                }
            },
            ScanMode::Osc => match byte {
                0x07 => {
                    // Terminated by BEL; sequence length is `ESC ]` (2) + buf + BEL (1).
                    self.finish_osc(1, events);
                    self.mode = ScanMode::Ground;
                }
                0x1b => {
                    self.mode = ScanMode::OscEsc;
                }
                _ => {
                    // Maximum OSC interior length before terminator is MAX_SEQUENCE_BYTES - 3.
                    if self.buf.len() < MAX_SEQUENCE_BYTES - 3 {
                        self.buf.push(byte);
                    } else {
                        self.buf.clear();
                        self.mode = ScanMode::OscOverflow;
                    }
                }
            },
            ScanMode::OscEsc => match byte {
                b'\\' => {
                    // Terminated by ST (`ESC \`); sequence length is `ESC ]` (2) + buf + ST (2).
                    self.finish_osc(2, events);
                    self.mode = ScanMode::Ground;
                }
                b']' => {
                    // Aborted previous OSC and started a new one.
                    self.buf.clear();
                    self.mode = ScanMode::Osc;
                }
                b'c' => {
                    self.buf.clear();
                    events.push(ScannerEvent::EphemeralClear);
                    self.mode = ScanMode::Ground;
                }
                0x1b => {
                    self.buf.clear();
                    self.mode = ScanMode::Esc;
                }
                _ => {
                    self.buf.clear();
                    self.mode = ScanMode::Ground;
                }
            },
            ScanMode::OscOverflow => match byte {
                0x07 => self.mode = ScanMode::Ground,
                0x1b => self.mode = ScanMode::OscOverflowEsc,
                _ => {}
            },
            ScanMode::OscOverflowEsc => match byte {
                b'\\' => self.mode = ScanMode::Ground,
                b']' => {
                    self.buf.clear();
                    self.mode = ScanMode::Osc;
                }
                b'c' => {
                    events.push(ScannerEvent::EphemeralClear);
                    self.mode = ScanMode::Ground;
                }
                0x1b => self.mode = ScanMode::Esc,
                _ => self.mode = ScanMode::Ground,
            },
        }
    }

    fn finish_osc(&mut self, terminator_bytes: usize, events: &mut Vec<ScannerEvent>) {
        // Total sequence bytes = 2 (`ESC ]`) + body + terminator_bytes.
        let total = 2 + self.buf.len() + terminator_bytes;
        if total <= MAX_SEQUENCE_BYTES
            && let Ok(text) = std::str::from_utf8(&self.buf)
        {
            if let Some(payload) = text.strip_prefix("7501;") {
                match parse_payload(payload) {
                    Some(Osc7501Frame::Status(status)) => {
                        events.push(ScannerEvent::Status(status));
                    }
                    Some(Osc7501Frame::Query) => {
                        events.push(ScannerEvent::Query);
                    }
                    None => {}
                }
            } else if let Some(shell_mark) = text.strip_prefix("133;") {
                // OSC 133;A (prompt start) or OSC 133;D (command finished) marks shell return.
                if shell_mark == "A"
                    || shell_mark.starts_with("A;")
                    || shell_mark == "D"
                    || shell_mark.starts_with("D;")
                {
                    events.push(ScannerEvent::EphemeralClear);
                }
            }
        }
        self.buf.clear();
    }
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode_base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(B64_TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn decode_b64_val(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_base64_utf8(input: &str, max_decoded_bytes: usize) -> Option<String> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || bytes.len() % 4 == 1 {
        return None;
    }
    // Strip up to 2 trailing '=' padding chars (accepts both padded and unpadded standard base64).
    let trimmed = if let Some(rest) = bytes.strip_suffix(b"==") {
        if !bytes.len().is_multiple_of(4) {
            return None;
        }
        rest
    } else if let Some(rest) = bytes.strip_suffix(b"=") {
        if !bytes.len().is_multiple_of(4) {
            return None;
        }
        rest
    } else {
        bytes
    };
    if trimmed.is_empty() || trimmed.len() % 4 == 1 {
        return None;
    }
    let decoded_len = (trimmed.len() / 4) * 3
        + match trimmed.len() % 4 {
            0 => 0,
            2 => 1,
            3 => 2,
            _ => return None,
        };
    if decoded_len > max_decoded_bytes {
        return None;
    }
    let mut out = Vec::with_capacity(decoded_len);
    let mut idx = 0;
    while idx + 4 <= trimmed.len() {
        let a = decode_b64_val(trimmed[idx])? as u32;
        let b = decode_b64_val(trimmed[idx + 1])? as u32;
        let c = decode_b64_val(trimmed[idx + 2])? as u32;
        let d = decode_b64_val(trimmed[idx + 3])? as u32;
        let n = (a << 18) | (b << 12) | (c << 6) | d;
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
        idx += 4;
    }
    match trimmed.len() - idx {
        0 => {}
        2 => {
            let a = decode_b64_val(trimmed[idx])? as u32;
            let b = decode_b64_val(trimmed[idx + 1])? as u32;
            if b & 0x0f != 0 {
                return None;
            }
            out.push(((a << 2) | (b >> 4)) as u8);
        }
        3 => {
            let a = decode_b64_val(trimmed[idx])? as u32;
            let b = decode_b64_val(trimmed[idx + 1])? as u32;
            let c = decode_b64_val(trimmed[idx + 2])? as u32;
            if c & 0x03 != 0 {
                return None;
            }
            let n = (a << 10) | (b << 4) | (c >> 2);
            out.push(((n >> 8) & 0xff) as u8);
            out.push((n & 0xff) as u8);
        }
        _ => return None,
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_roundtrips_full_osc_7501_status() {
        let status = ProgramStatus {
            state: ProgramState::Blocked,
            kind: Some(BlockKind::Permission),
            progress: Some(42),
            id: Some("build/tests.unit".into()),
            app: Some("claude".into()),
            title: Some("需要权限确认".into()),
            msg: Some("Apply 3 to add, 1 to change, 0 to destroy?".into()),
        };
        let seq = format_sequence(&status).unwrap();
        let mut scanner = Osc7501Scanner::new();
        let events = scanner.feed(seq.as_bytes());
        assert_eq!(events, vec![ScannerEvent::Status(status)]);
    }

    #[test]
    fn scanner_handles_chunk_boundaries_bel_st_queries_and_resets() {
        let mut scanner = Osc7501Scanner::new();
        let stream = b"normal output \x1b]7501;?\x07more\x1b]7501;state=working:app=codex:progress=80\x1b\\tail\x1b]133;A\x07\x1bc\x1b]7501;state=done:app=codex\x07";
        let mut collected = Vec::new();
        for chunk in stream.chunks(3) {
            collected.extend(scanner.feed(chunk));
        }
        assert_eq!(
            collected,
            vec![
                ScannerEvent::Query,
                ScannerEvent::Status(ProgramStatus {
                    state: ProgramState::Working,
                    kind: None,
                    progress: Some(80),
                    id: None,
                    app: Some("codex".into()),
                    title: None,
                    msg: None,
                }),
                ScannerEvent::EphemeralClear,
                ScannerEvent::EphemeralClear,
                ScannerEvent::Status(ProgramStatus {
                    state: ProgramState::Done,
                    kind: None,
                    progress: None,
                    id: None,
                    app: Some("codex".into()),
                    title: None,
                    msg: None,
                }),
            ]
        );
    }

    #[test]
    fn rejects_invalid_fields_and_spec_limit_violations_whole() {
        // Missing required state
        assert!(parse_payload("app=claude").is_none());
        // Duplicate key
        assert!(parse_payload("state=working:state=done").is_none());
        // kind without blocked
        assert!(parse_payload("state=working:kind=permission").is_none());
        // progress on done
        assert!(parse_payload("state=done:progress=100").is_none());
        // progress > 100
        assert!(parse_payload("state=working:progress=101").is_none());
        // id > 8 segments
        assert!(parse_payload("state=working:id=a/b/c/d/e/f/g/h/i").is_none());
        // id segment > 32 bytes
        let long_seg = "a".repeat(33);
        assert!(parse_payload(&format!("state=working:id={long_seg}")).is_none());
        // app > 32 bytes
        let long_app = "x".repeat(33);
        assert!(parse_payload(&format!("state=working:app={long_app}")).is_none());
        // title > 192 decoded bytes
        let long_title = encode_base64(&[b't'; 193]);
        assert!(parse_payload(&format!("state=done:title={long_title}")).is_none());
        // msg > 2048 decoded bytes
        let long_msg = encode_base64(&[b'm'; 2049]);
        assert!(parse_payload(&format!("state=done:msg={long_msg}")).is_none());
        // Invalid UTF-8 in base64 msg
        let bad_utf8 = encode_base64(&[0xff, 0xfe]);
        assert!(parse_payload(&format!("state=done:msg={bad_utf8}")).is_none());
        // Sequence overflow resets cleanly and does not corrupt subsequent valid frames
        let mut scanner = Osc7501Scanner::new();
        let mut oversized = Vec::from(&b"\x1b]7501;state=done:msg="[..]);
        oversized.extend(std::iter::repeat_n(b'A', MAX_SEQUENCE_BYTES + 100));
        oversized.extend_from_slice(b"\x07\x1b]7501;state=error:app=pi\x07");
        let events = scanner.feed(&oversized);
        assert_eq!(
            events,
            vec![ScannerEvent::Status(ProgramStatus {
                state: ProgramState::Error,
                kind: None,
                progress: None,
                id: None,
                app: Some("pi".into()),
                title: None,
                msg: None,
            })]
        );
    }

    #[test]
    fn infers_known_providers_from_osc_7501_app() {
        assert_eq!(infer_provider(Some("claude")), Provider::Claude);
        assert_eq!(infer_provider(Some("claude-code")), Provider::Claude);
        assert_eq!(infer_provider(Some("codex")), Provider::Codex);
        assert_eq!(infer_provider(Some("pi")), Provider::Pi);
        assert_eq!(infer_provider(Some("opencode")), Provider::Opencode);
        assert_eq!(infer_provider(Some("cursor")), Provider::Cursor);
        assert_eq!(infer_provider(Some("terraform")), Provider::Codex);
        assert_eq!(infer_provider(None), Provider::Codex);
    }

    #[test]
    fn strict_base64_and_unknown_report_fields_are_enforced() {
        // Unpadded valid base64 decodes cleanly ("A" = "QQ", "AB" = "QUI").
        let unpadded = parse_payload("state=done:title=QQ:msg=QUI").expect("unpadded base64");
        assert_eq!(
            unpadded,
            Osc7501Frame::Status(ProgramStatus {
                state: ProgramState::Done,
                kind: None,
                progress: None,
                id: None,
                app: None,
                title: Some("A".into()),
                msg: Some("AB".into()),
            })
        );
        // Invalid padding and non-canonical trailing bits are rejected.
        for bad in ["AA=", "====", "Q=Q=", "QR==", "QWF="] {
            assert!(
                parse_payload(&format!("state=done:msg={bad}")).is_none(),
                "must reject invalid base64 `{bad}`"
            );
        }
        // Forged internal fields on TerminalStatusReport are rejected by deny_unknown_fields.
        for field in ["schema_version", "event_id", "node", "host", "request_id"] {
            let json = serde_json::json!({
                "session_id": "s1",
                "cwd": "/tmp",
                "status": {"state": "done", "app": "claude"},
                field: "forged"
            });
            assert!(
                serde_json::from_value::<TerminalStatusReport>(json).is_err(),
                "must reject unknown field `{field}`"
            );
        }
    }

    #[test]
    fn passthrough_strips_only_capability_queries_across_chunk_splits() {
        let mut scanner = Osc7501Scanner::new();
        let stream = concat!(
            "\x1b[32mhi\x1b[0m",
            "\x1b]7501;?\x07",
            "mid",
            "\x1b]7501;state=working:app=claude\x1b\\",
            "\x1b]7501;?\x1b\\",
            "end"
        );
        let mut out = Vec::new();
        let mut events = Vec::new();
        for chunk in stream.as_bytes().chunks(3) {
            let (pass, ev) = scanner.feed_passthrough(chunk);
            out.extend_from_slice(&pass);
            events.extend(ev);
        }
        out.extend_from_slice(&scanner.flush_passthrough());
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\x1b[32mhi\x1b[0mmid\x1b]7501;state=working:app=claude\x1b\\end"
        );
        assert_eq!(events.len(), 3);
        assert_eq!(events[0], ScannerEvent::Query);
        assert!(matches!(events[1], ScannerEvent::Status(_)));
        assert_eq!(events[2], ScannerEvent::Query);
    }

    #[test]
    fn infer_provider_recognizes_antigravity_aliases() {
        for app in ["antigravity", "antigravity-cli", "antigravity_acp", "agy"] {
            assert_eq!(infer_provider(Some(app)), Provider::Antigravity);
        }
    }
}
