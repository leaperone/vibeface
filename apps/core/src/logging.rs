//! One structured log per Node: JSON lines in `node.log`, rotated by size while the Node runs.
//! Every record, whether from `tracing`, a browser, the CLI or a subprocess's stderr, is written
//! by [`Sink::write`], the one place that redacts and that counts repeats instead of writing them.
mod private_paths;

use self::private_paths::PrivatePaths;
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, RwLock},
};
use tracing::field::{Field, Visit};
use tracing_subscriber::{layer::Context, registry::LookupSpan};

pub const FILE: &str = "node.log";
pub const MAX_FILE_BYTES: u64 = 8 << 20;
/// Files kept, the current one included.
pub const KEEP_FILES: usize = 5;
/// One submitted record as JSON, all fields included.
pub const MAX_RECORD_BYTES: usize = 8 * 1024;
pub const MAX_BATCH: usize = 20;
/// Submitted records per sender per minute.
pub const RATE_PER_MINUTE: u32 = 120;
pub const MAX_READ: usize = 20_000;
/// A record that says what one written this recently said is counted, not written again.
pub const REPEAT_WINDOW_MS: i64 = 60_000;
/// Records whose repeats are counted at once; the oldest gives way to a new one.
pub const MAX_REPEATS: usize = 256;
/// Events logged only when a state changes, so a copy means the state flipped back: held as a
/// repeat, the latest state would read wrong until its window ended.
const STATE_EVENTS: &[&str] = &[
    "peer.online",
    "peer.offline",
    "mesh.neighbor_up",
    "mesh.neighbor_down",
    "sync.write_state",
    "work.state",
    "work.stalled",
    "work.recovered",
    "work.looping",
    "work.loop_ended",
    "app_server.unresponsive",
    "app_server.recovered",
    "sync.stalled",
    "sync.recovered",
];
static PRIVATE_PATHS: OnceLock<RwLock<PrivatePaths>> = OnceLock::new();

pub fn add_private_path(path: &Path) {
    if !path.is_absolute() || path.parent().is_none() {
        return;
    }
    PRIVATE_PATHS
        .get_or_init(Default::default)
        .write()
        .expect("private paths")
        .add_path(path);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Node,
    Web,
    Agent,
    Cli,
    Codex,
    /// The native desktop app, through `/api/log`.
    Desktop,
    /// The phone app, through the device channel's `log` command.
    Mobile,
}

impl std::str::FromStr for Level {
    type Err = anyhow::Error;
    fn from_str(text: &str) -> Result<Self> {
        serde_json::from_value(Value::String(text.to_ascii_lowercase()))
            .context("level is one of trace, debug, info, warn, error")
    }
}

impl std::str::FromStr for Source {
    type Err = anyhow::Error;
    fn from_str(text: &str) -> Result<Self> {
        serde_json::from_value(Value::String(text.to_ascii_lowercase()))
            .context("source is one of node, web, agent, cli, codex, desktop, mobile")
    }
}

/// One line of `node.log`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub ts_ms: i64,
    pub level: Level,
    pub source: Source,
    /// Stable dotted name such as `web.uncaught` or `work.state`; a plain `tracing` call without
    /// one gets its module path.
    pub event: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub fields: Map<String, Value>,
}

impl Record {
    /// Whether `other` says the same thing, whenever it was said.
    fn repeats(&self, other: &Record) -> bool {
        let Record {
            ts_ms: _,
            level,
            source,
            event,
            message,
            conversation_id,
            work_id,
            trigger,
            thread_id,
            fields,
        } = self;
        (
            level,
            source,
            event,
            message,
            conversation_id,
            work_id,
            thread_id,
            trigger,
            fields,
        ) == (
            &other.level,
            &other.source,
            &other.event,
            &other.message,
            &other.conversation_id,
            &other.work_id,
            &other.thread_id,
            &other.trigger,
            &other.fields,
        )
    }
}

struct PrefixGroup {
    prefix: String,
    indices: Vec<usize>,
}

struct PatternFilter {
    /// Patterns grouped by 2-byte longest-common prefix so `str::find` uses SIMD Two-Way search.
    groups: Vec<PrefixGroup>,
    min_len: usize,
}

impl PatternFilter {
    fn build(patterns: &[String], min_len: usize) -> Self {
        let mut by_prefix2: HashMap<[u8; 2], Vec<usize>> = HashMap::new();
        for (idx, pat) in patterns.iter().enumerate() {
            let bytes = pat.as_bytes();
            if bytes.len() < min_len || bytes.len() < 2 {
                continue;
            }
            by_prefix2
                .entry([bytes[0], bytes[1]])
                .or_default()
                .push(idx);
        }
        let mut groups = Vec::with_capacity(by_prefix2.len());
        for (_, indices) in by_prefix2 {
            let first = patterns[indices[0]].as_str();
            let first_bytes = first.as_bytes();
            let mut lcp_len = first.len();
            for &idx in &indices[1..] {
                let other = patterns[idx].as_bytes();
                let mut common = 0;
                let max = lcp_len.min(other.len());
                while common < max && first_bytes[common] == other[common] {
                    common += 1;
                }
                lcp_len = common;
            }
            while lcp_len > 0 && !first.is_char_boundary(lcp_len) {
                lcp_len -= 1;
            }
            groups.push(PrefixGroup {
                prefix: first[..lcp_len].to_owned(),
                indices,
            });
        }
        Self { groups, min_len }
    }

    fn replace_all<'a>(
        &self,
        text: &'a str,
        patterns: &[String],
        replacement: &str,
    ) -> std::borrow::Cow<'a, str> {
        if self.groups.is_empty() || text.len() < self.min_len {
            return std::borrow::Cow::Borrowed(text);
        }
        let mut matched: Vec<usize> = Vec::new();
        for group in &self.groups {
            if group.indices.len() == 1 {
                let pat_idx = group.indices[0];
                if text.contains(patterns[pat_idx].as_str()) {
                    matched.push(pat_idx);
                }
                continue;
            }
            let prefix = group.prefix.as_str();
            let mut offset = 0;
            while let Some(rel) = text[offset..].find(prefix) {
                let pos = offset + rel;
                let rest = &text[pos..];
                for &pat_idx in &group.indices {
                    if rest.starts_with(patterns[pat_idx].as_str()) && !matched.contains(&pat_idx) {
                        matched.push(pat_idx);
                    }
                }
                offset = pos + 1;
                while offset < text.len() && !text.is_char_boundary(offset) {
                    offset += 1;
                }
                if offset >= text.len() {
                    break;
                }
            }
        }
        if matched.is_empty() {
            return std::borrow::Cow::Borrowed(text);
        }
        matched.sort_unstable();
        let mut owned = text.to_owned();
        for pat_idx in matched {
            owned = owned.replace(patterns[pat_idx].as_str(), replacement);
        }
        std::borrow::Cow::Owned(owned)
    }
}

thread_local! {
    static REDACT_FILTER_CACHE: std::cell::RefCell<Option<(Vec<String>, PatternFilter)>> =
        const { std::cell::RefCell::new(None) };
}

fn with_cached_filter<R>(secrets: &[String], f: impl FnOnce(&PatternFilter) -> R) -> R {
    REDACT_FILTER_CACHE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let needs_rebuild = match slot.as_ref() {
            Some((cached, _)) => cached.as_slice() != secrets,
            None => true,
        };
        if needs_rebuild {
            let filter = PatternFilter::build(secrets, 8);
            *slot = Some((secrets.to_vec(), filter));
        }
        let (_, filter) = slot.as_ref().expect("filter populated");
        f(filter)
    })
}

fn redact_with_filter(
    text: &str,
    secrets: &[String],
    secret_filter: &PatternFilter,
    json: bool,
) -> String {
    // Registered paths are absolute, including their JSON-escaped forms.
    let mut cow = if text.contains(['/', '\\'])
        && let Some(paths) = PRIVATE_PATHS.get()
    {
        let paths = paths.read().expect("private paths");
        if json {
            paths.redact_record(text)
        } else {
            paths.redact(text)
        }
    } else {
        std::borrow::Cow::Borrowed(text)
    };
    let replaced = secret_filter.replace_all(&cow, secrets, "[redacted]");
    if let std::borrow::Cow::Owned(owned) = replaced {
        cow = std::borrow::Cow::Owned(owned);
    }
    redact_tokens(cow.into_owned())
}

fn redact_tokens(mut text: String) -> String {
    for marker in ["Bearer ", "bearer "] {
        blank_after(&mut text, marker, true, "[redacted]", |c| {
            c.is_ascii_alphanumeric() || "-._~+/=".contains(c)
        });
    }
    blank_after(&mut text, "vibeface1", false, "[invite]", |c| {
        c.is_ascii_alphanumeric()
    });
    for marker in ["vfm_", "vfmo_", "vfmr_", "vfap_", "vfac_"] {
        blank_after(&mut text, marker, false, "[redacted]", |c| {
            c.is_ascii_alphanumeric() || c == '_'
        });
    }
    text
}

/// Chat drafts need real workspace paths, which are hidden in diagnostic logs.
pub fn redact_chat_reply(text: &str, provider_secrets: &[String]) -> String {
    let mut clean = blank_credentials(text, provider_secrets);
    if let Some(sink) = SINK.get() {
        clean = blank_credentials(&clean, &sink.secrets.read().expect("log secrets").values);
    }
    for secret in provider_secrets
        .iter()
        .filter(|s| (4..8).contains(&s.len()))
    {
        clean = clean.replace(secret, "[redacted]");
    }
    sanitize_shared_field(&clean, true)
}

/// Blanks known secrets, invite tickets and bearer credentials. Every log line passes here.
pub fn redact(text: &str, secrets: &[String]) -> String {
    with_cached_filter(secrets, |filter| {
        redact_with_filter(text, secrets, filter, false)
    })
}

fn blank_credentials(text: &str, credentials: &[String]) -> String {
    let filtered = with_cached_filter(credentials, |filter| {
        filter.replace_all(text, credentials, "[redacted]")
    });
    redact_tokens(filtered.into_owned())
}

fn blank_after(
    text: &mut String,
    marker: &str,
    keep_marker: bool,
    with: &str,
    part: impl Fn(char) -> bool,
) {
    let mut from = 0;
    while let Some(found) = text[from..].find(marker) {
        let start = from + found;
        let body = start + marker.len();
        let end = text[body..]
            .find(|c| !part(c))
            .map_or(text.len(), |n| body + n);
        if end == body {
            from = body;
            continue;
        }
        let blank = if keep_marker { body } else { start };
        text.replace_range(blank..end, with);
        from = blank + with.len();
    }
}

fn path(dir: &Path, index: usize) -> PathBuf {
    match index {
        0 => dir.join(FILE),
        n => dir.join(format!("{FILE}.{n}")),
    }
}

fn open(path: &Path) -> std::io::Result<fs::File> {
    vibeface_bridge::platform::privatefs::append_or_create(path)
}

struct Rotating {
    dir: PathBuf,
    file: Option<fs::File>,
    len: u64,
    max_bytes: u64,
    keep: usize,
}

impl Rotating {
    fn write(&mut self, line: &[u8]) -> std::io::Result<()> {
        if self.len > 0 && self.len + line.len() as u64 > self.max_bytes {
            self.rotate()?;
        }
        self.file
            .as_mut()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "log sink closed"))?
            .write_all(line)?;
        self.len += line.len() as u64;
        Ok(())
    }

    fn rotate(&mut self) -> std::io::Result<()> {
        for index in (0..self.keep - 1).rev() {
            let _ = fs::rename(path(&self.dir, index), path(&self.dir, index + 1));
        }
        self.file = Some(open(&path(&self.dir, 0))?);
        self.len = 0;
        Ok(())
    }
}

/// A record written within the last [`REPEAT_WINDOW_MS`] and the copies of it that came since.
struct Repeat {
    /// Fingerprint of the record's fixed scalar fields for fast repeat rejection.
    hash: u64,
    /// As first written; `ts_ms` is when its window opened.
    record: Record,
    count: u64,
    first_ms: i64,
    last_ms: i64,
}

fn repeat_hash(record: &Record) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::mem::discriminant(&record.level).hash(&mut hasher);
    std::mem::discriminant(&record.source).hash(&mut hasher);
    record.event.hash(&mut hasher);
    record.message.hash(&mut hasher);
    record.conversation_id.hash(&mut hasher);
    record.work_id.hash(&mut hasher);
    record.thread_id.hash(&mut hasher);
    record.trigger.hash(&mut hasher);
    record.fields.len().hash(&mut hasher);
    hasher.finish()
}

/// Maximum runtime secrets/credentials retained for redaction beyond startup environment secrets.
const MAX_SECRETS: usize = 256;
/// Retention window and cap for per-sender log sequence tracking.
const SEQ_TTL_MS: i64 = 24 * 60 * 60_000;
const MAX_SEQ_SENDERS: usize = 512;

fn push_secret(secrets: &mut Vec<String>, pinned: usize, secret: &str, max: usize) {
    if secret.len() < 8 {
        return;
    }
    if let Some(pos) = secrets.iter().position(|known| known == secret) {
        if pos >= pinned && pos + 1 < secrets.len() {
            let item = secrets.remove(pos);
            secrets.push(item);
        }
        return;
    }
    let limit = max.max(pinned);
    while secrets.len() >= limit && secrets.len() > pinned {
        secrets.remove(pinned);
    }
    secrets.push(secret.to_owned());
}

struct SecretStore {
    values: Vec<String>,
    filter: PatternFilter,
}

/// The Node's log file and the secrets it must never contain.
pub struct Sink {
    file: Mutex<Rotating>,
    secrets: RwLock<SecretStore>,
    pinned_secrets: usize,
    repeats: Mutex<Vec<Repeat>>,
}

impl Sink {
    pub fn open(dir: &Path, max_bytes: u64, keep: usize) -> Result<Self> {
        ensure!(
            keep >= 2,
            "keep the current log file and at least one rotation"
        );
        let current = path(dir, 0);
        let file = open(&current)?;
        let len = file.metadata()?.len();
        let env_secrets = environment_secrets();
        let pinned_secrets = env_secrets.len();
        let filter = PatternFilter::build(&env_secrets, 8);
        Ok(Self {
            file: Mutex::new(Rotating {
                dir: dir.to_owned(),
                file: Some(file),
                len,
                max_bytes,
                keep,
            }),
            secrets: RwLock::new(SecretStore {
                values: env_secrets,
                filter,
            }),
            pinned_secrets,
            repeats: Mutex::default(),
        })
    }

    pub fn add_secret(&self, secret: &str) {
        let mut secrets = self.secrets.write().expect("log secrets");
        push_secret(
            &mut secrets.values,
            self.pinned_secrets,
            secret,
            MAX_SECRETS,
        );
        secrets.filter = PatternFilter::build(&secrets.values, 8);
    }

    fn redact(&self, text: &str, json: bool) -> String {
        let secrets = self.secrets.read().expect("log secrets");
        redact_with_filter(text, &secrets.values, &secrets.filter, json)
    }

    #[cfg(test)]
    fn close(&self, dir: &Path) -> Result<()> {
        let mut rotating = self
            .file
            .lock()
            .map_err(|_| anyhow::anyhow!("log sink lock poisoned"))?;
        ensure!(rotating.dir == dir, "log sink fixture directory changed");
        rotating.file = None;
        Ok(())
    }

    /// Writes `record`, unless one written within the last [`REPEAT_WINDOW_MS`] said the same:
    /// that copy is counted, and one line with the count follows when the window ends. The Node's
    /// own [`STATE_EVENTS`] records are always written when they come.
    pub fn write(&self, record: &Record) {
        let mut repeats = self.repeats.lock().expect("log repeats");
        self.end_windows(&mut repeats, record.ts_ms, false);
        if record.source == Source::Node && STATE_EVENTS.contains(&record.event.as_str()) {
            if let Some(line) = self.line(record) {
                self.append(&line);
            }
            return;
        }
        let hash = repeat_hash(record);
        if let Some(repeat) = repeats
            .iter_mut()
            .find(|repeat| repeat.hash == hash && repeat.record.repeats(record))
        {
            if repeat.count == 0 {
                repeat.first_ms = record.ts_ms;
            }
            repeat.count += 1;
            repeat.last_ms = record.ts_ms;
            return;
        }
        let Some(line) = self.line(record) else {
            return;
        };
        // A record too large to keep is written every time it comes.
        if line.len() <= MAX_RECORD_BYTES {
            if repeats.len() >= MAX_REPEATS
                && let Some(oldest) =
                    (0..repeats.len()).min_by_key(|&index| repeats[index].record.ts_ms)
            {
                let oldest = repeats.swap_remove(oldest);
                self.write_count(&oldest, record.ts_ms);
            }
            repeats.push(Repeat {
                hash,
                record: record.clone(),
                count: 0,
                first_ms: 0,
                last_ms: 0,
            });
        }
        self.append(&line);
    }

    /// Writes the repeat counts of the windows that ended by `now_ms`, or with `all` of every
    /// window, as when the Node stops.
    pub fn settle(&self, now_ms: i64, all: bool) {
        self.end_windows(&mut self.repeats.lock().expect("log repeats"), now_ms, all);
    }

    /// A window that ends with copies writes their count and opens again, so a record that
    /// keeps coming is one line a window; one that ends without is forgotten. A clock set far
    /// back ends a window too, so it cannot hold its count until the clock catches up.
    fn end_windows(&self, repeats: &mut Vec<Repeat>, now_ms: i64, all: bool) {
        repeats.retain_mut(|repeat| {
            let age = now_ms.saturating_sub(repeat.record.ts_ms);
            let open = age.saturating_abs() < REPEAT_WINDOW_MS;
            if open && !all {
                return true;
            }
            if repeat.count == 0 {
                return false;
            }
            self.write_count(repeat, now_ms);
            repeat.record.ts_ms = now_ms;
            repeat.count = 0;
            !all
        });
    }

    /// The record again, with how many copies came and when the first and last did.
    fn write_count(&self, repeat: &Repeat, now_ms: i64) {
        if repeat.count == 0 {
            return;
        }
        let mut summary = repeat.record.clone();
        summary.ts_ms = now_ms;
        for (name, value) in [
            ("repeated", Value::from(repeat.count)),
            ("first_ms", Value::from(repeat.first_ms)),
            ("last_ms", Value::from(repeat.last_ms)),
        ] {
            summary.fields.insert(name.to_owned(), value);
        }
        if let Some(line) = self.line(&summary) {
            self.append(&line);
        }
    }

    fn line(&self, record: &Record) -> Option<String> {
        let line = serde_json::to_string(record).ok()?;
        let mut line = self.redact(&line, true);
        line.push('\n');
        Some(line)
    }

    fn append(&self, line: &str) {
        let _ = self.file.lock().expect("log file").write(line.as_bytes());
    }
}

pub use vibeface_bridge::credential_name;

/// Model keys and other credentials the Node process was started with.
fn environment_secrets() -> Vec<String> {
    let mut out = Vec::new();
    for (key, value) in std::env::vars() {
        if value.len() >= 8 && credential_name(&key) && !out.iter().any(|known| known == &value) {
            out.push(value);
        }
    }
    out
}

/// Keys and tokens that stay on this device: out of its logs and out of every record it signs.
struct Credentials {
    values: Vec<String>,
    pinned: usize,
}

static CREDENTIALS: OnceLock<Mutex<Credentials>> = OnceLock::new();

fn credentials() -> std::sync::MutexGuard<'static, Credentials> {
    CREDENTIALS
        .get_or_init(|| {
            let values = environment_secrets();
            let pinned = values.len();
            Mutex::new(Credentials { values, pinned })
        })
        .lock()
        .expect("credentials")
}

/// Keeps `credential` out of node.log and out of every event this Node writes from now on.
pub fn add_credential(credential: &str) {
    add_secret(credential);
    let mut known = credentials();
    let pinned = known.pinned;
    push_secret(&mut known.values, pinned, credential, MAX_SECRETS);
}

fn sanitize_shared_field(text: &str, free_text: bool) -> String {
    let blanked = blank_credentials(text, &credentials().values);
    if free_text
        && let std::borrow::Cow::Owned(clean) = vibeface_bridge::redact_pasted_credentials(&blanked)
    {
        return clean;
    }
    blanked
}

/// Only inspect free text for key-shaped strings. IDs and digests are opaque protocol values.
pub fn blank_credentials_in(value: &mut Value) -> bool {
    fn clean(value: &mut Value, free_text: bool) -> bool {
        match value {
            Value::String(text) => {
                let blanked = sanitize_shared_field(text, free_text);
                let changed = *text != blanked;
                *text = blanked;
                changed
            }
            Value::Array(items) => items
                .iter_mut()
                .fold(false, |found, item| clean(item, free_text) | found),
            Value::Object(items) => items.iter_mut().fold(false, |found, (key, item)| {
                let is_text = matches!(
                    key.as_str(),
                    "name"
                        | "memory"
                        | "project"
                        | "instructions"
                        | "text"
                        | "content"
                        | "reply"
                        | "title"
                        | "prompt"
                        | "reason"
                        | "result_text"
                        | "failure_reason"
                );
                clean(item, is_text) | found
            }),
            _ => false,
        }
    }
    clean(value, true)
}

static SINK: OnceLock<Arc<Sink>> = OnceLock::new();

/// Keeps `secret` out of every later log line of this process.
pub fn add_secret(secret: &str) {
    if let Some(sink) = SINK.get() {
        sink.add_secret(secret);
    }
}

/// `text` with the secrets known to this process blanked, for a raw cause shown outside node.log.
pub fn scrub(text: &str) -> String {
    match SINK.get() {
        Some(sink) => sink.redact(text, false),
        None => redact(text, &environment_secrets()),
    }
}

/// Sends this test process's log records to `dir` without a `tracing` subscriber.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn capture(dir: &Path) -> Result<()> {
    SINK.set(Arc::new(Sink::open(dir, MAX_FILE_BYTES, KEEP_FILES)?))
        .map_err(|_| anyhow::anyhow!("the test log is already captured"))
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn close_capture(dir: &Path) -> Result<()> {
    if let Some(sink) = SINK.get() {
        sink.close(dir)?;
    }
    Ok(())
}

pub fn write(record: &Record) {
    if let Some(sink) = SINK.get() {
        sink.write(record);
    }
}

/// Writes every repeat count still held; the Node calls this as it stops, so none is lost.
pub fn flush() {
    if let Some(sink) = SINK.get() {
        sink.settle(crate::clock::now_ms(), true);
    }
}

/// What shows when `RUST_LOG` is unset: info for vibeface and warn for libraries. iroh's
/// connection handling and gossip dialing warn about every stranger's failed handshake and every
/// peer that is away, which the Node's own `mesh.*` and `peer.*` events cover, so those two show
/// errors only. `quiet_libraries` turns library logs off for commands that report their own
/// outcome, such as `join`, whose transient iroh warnings and errors read as failures.
fn default_filter(quiet_libraries: bool) -> String {
    let libraries = if quiet_libraries {
        "off"
    } else {
        "warn,iroh::protocol=error,iroh_gossip::net=error,iroh_gossip::net::util=warn"
    };
    format!("{libraries},vibeface=info,vibeface_bridge=info")
}

/// Filters by [`default_filter`] unless `RUST_LOG` says otherwise. A serving Node writes
/// structured records to `node.log` and copies text to stderr only on a terminal, so a service's
/// own stderr file keeps just crashes.
pub fn init(data_dir: Option<&Path>, quiet_libraries: bool) {
    use std::io::IsTerminal as _;
    use tracing_subscriber::{EnvFilter, fmt, prelude::*};
    let sink = data_dir.and_then(|dir| {
        let sink = Arc::new(Sink::open(dir, MAX_FILE_BYTES, KEEP_FILES).ok()?);
        SINK.set(sink.clone()).ok()?;
        Some(sink)
    });
    if let Some(sink) = sink.clone() {
        // A window ends on time even while nothing else is logged, so a crash loses one at most.
        let _ = std::thread::Builder::new()
            .name("log-repeats".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    sink.settle(crate::clock::now_ms(), false);
                }
            });
    }
    let terminal = sink.is_none() || std::io::stderr().is_terminal();
    tracing_subscriber::registry()
        .with(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new(default_filter(quiet_libraries))),
        )
        .with(sink.map(|sink| Layer { sink }))
        .with(terminal.then(|| fmt::layer().with_writer(std::io::stderr)))
        .init();
    if data_dir.is_some() {
        record_panics();
    }
}

/// Logs every panic as `node.panic` before the default report, so `node.log` names its place.
/// A panic while logging one skips the log and goes straight to the default report.
fn record_panics() {
    thread_local! {
        static RECORDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if RECORDING.replace(true) {
            previous(info);
            return;
        }
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .map(|text| (*text).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic without a message".into());
        let location = info
            .location()
            .map(|at| format!("{}:{}", at.file(), at.line()))
            .unwrap_or_default();
        tracing::error!(event = "node.panic", location, "{message}");
        flush();
        crate::memory_guard::note_panic();
        RECORDING.set(false);
        previous(info);
    }));
}

/// Turns `tracing` events into records. The ids and `source` come from the event's fields or
/// any enclosing span's, so a span around a turn tags every line inside it.
pub struct Layer {
    sink: Arc<Sink>,
}

#[derive(Clone, Default)]
struct Tags {
    source: Option<Source>,
    event: Option<String>,
    conversation_id: Option<String>,
    work_id: Option<String>,
    trigger: Option<String>,
    thread_id: Option<String>,
}

impl Tags {
    fn inherit(&mut self, outer: &Tags) {
        self.source = self.source.or(outer.source);
        for (mine, theirs) in [
            (&mut self.event, &outer.event),
            (&mut self.conversation_id, &outer.conversation_id),
            (&mut self.work_id, &outer.work_id),
            (&mut self.trigger, &outer.trigger),
            (&mut self.thread_id, &outer.thread_id),
        ] {
            if mine.is_none() {
                mine.clone_from(theirs);
            }
        }
    }
}

struct Collect<'a> {
    tags: &'a mut Tags,
    message: Option<String>,
    fields: Option<&'a mut Map<String, Value>>,
}

impl Collect<'_> {
    fn put(&mut self, name: &str, value: Value) {
        let text = || match &value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        match name {
            "message" => self.message = Some(text()),
            "source" => self.tags.source = text().parse().ok(),
            "event" => self.tags.event = Some(text()),
            "conversation_id" => self.tags.conversation_id = Some(text()),
            "work_id" => self.tags.work_id = Some(text()),
            "trigger" => self.tags.trigger = Some(text()),
            "thread_id" => self.tags.thread_id = Some(text()),
            _ => {
                if let Some(fields) = self.fields.as_deref_mut() {
                    fields.insert(name.to_owned(), value);
                }
            }
        }
    }
}

impl Visit for Collect<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.put(field.name(), Value::String(format!("{value:?}")));
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field.name(), Value::String(value.to_owned()));
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.put(field.name(), value.into());
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.put(field.name(), value.into());
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.put(field.name(), value.into());
    }
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.put(field.name(), value.into());
    }
    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.put(field.name(), Value::String(value.to_string()));
    }
}

impl<S> tracing_subscriber::Layer<S> for Layer
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        ctx: Context<'_, S>,
    ) {
        let mut tags = Tags::default();
        attrs.record(&mut Collect {
            tags: &mut tags,
            message: None,
            fields: None,
        });
        if let Some(span) = ctx.span(id) {
            span.extensions_mut().insert(tags);
        }
    }

    fn on_record(
        &self,
        id: &tracing::span::Id,
        values: &tracing::span::Record<'_>,
        ctx: Context<'_, S>,
    ) {
        if let Some(span) = ctx.span(id)
            && let Some(tags) = span.extensions_mut().get_mut::<Tags>()
        {
            values.record(&mut Collect {
                tags,
                message: None,
                fields: None,
            });
        }
    }

    fn on_event(&self, event: &tracing::Event<'_>, ctx: Context<'_, S>) {
        let mut tags = Tags::default();
        let mut fields = Map::new();
        let mut collect = Collect {
            tags: &mut tags,
            message: None,
            fields: Some(&mut fields),
        };
        event.record(&mut collect);
        let message = collect.message.take().unwrap_or_default();
        if let Some(scope) = ctx.event_scope(event) {
            for span in scope {
                if let Some(outer) = span.extensions().get::<Tags>() {
                    tags.inherit(outer);
                }
            }
        }
        let metadata = event.metadata();
        let level = match *metadata.level() {
            tracing::Level::ERROR => Level::Error,
            tracing::Level::WARN => Level::Warn,
            tracing::Level::INFO => Level::Info,
            tracing::Level::DEBUG => Level::Debug,
            tracing::Level::TRACE => Level::Trace,
        };
        self.sink.write(&Record {
            ts_ms: crate::clock::now_ms(),
            level,
            source: tags.source.unwrap_or(Source::Node),
            event: tags.event.unwrap_or_else(|| metadata.target().to_owned()),
            message,
            conversation_id: tags.conversation_id,
            work_id: tags.work_id,
            trigger: tags.trigger,
            thread_id: tags.thread_id,
            fields,
        });
    }
}

/// Which records to read; every condition must hold.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Filter {
    pub since_ms: Option<i64>,
    pub until_ms: Option<i64>,
    /// The least severe level shown.
    pub level: Option<Level>,
    /// Empty shows every source.
    pub sources: Vec<Source>,
    pub conversation_id: Option<String>,
    pub work_id: Option<String>,
    pub trigger: Option<String>,
    pub event: Option<String>,
    /// Case-insensitive, in the message, event, ids or fields.
    pub text: Option<String>,
    /// The newest this many; defaults to 1000, at most [`MAX_READ`].
    pub limit: Option<usize>,
}

impl Filter {
    pub fn matches(&self, record: &Record) -> bool {
        let lower_text = self.text.as_deref().map(str::to_lowercase);
        let mut fields_buf = Vec::new();
        self.matches_prepared(record, lower_text.as_deref(), &mut fields_buf)
    }

    fn matches_prepared(
        &self,
        record: &Record,
        lower_text: Option<&str>,
        fields_buf: &mut Vec<u8>,
    ) -> bool {
        let same = |wanted: &Option<String>, have: &Option<String>| {
            wanted
                .as_ref()
                .is_none_or(|wanted| have.as_ref() == Some(wanted))
        };
        if !(self.since_ms.is_none_or(|since| record.ts_ms >= since)
            && self.until_ms.is_none_or(|until| record.ts_ms <= until)
            && self.level.is_none_or(|level| record.level >= level)
            && (self.sources.is_empty() || self.sources.contains(&record.source))
            && same(&self.conversation_id, &record.conversation_id)
            && same(&self.work_id, &record.work_id)
            && same(&self.trigger, &record.trigger)
            && self
                .event
                .as_ref()
                .is_none_or(|event| *event == record.event))
        {
            return false;
        }
        let Some(needle) = lower_text else {
            return true;
        };
        let contains_needle = |haystack: &str| {
            if needle.is_ascii() && haystack.is_ascii() {
                contains_ascii_ci(haystack.as_bytes(), needle.as_bytes())
            } else {
                haystack.to_lowercase().contains(needle)
            }
        };
        if [
            Some(&record.message),
            Some(&record.event),
            record.conversation_id.as_ref(),
            record.work_id.as_ref(),
            record.trigger.as_ref(),
            record.thread_id.as_ref(),
        ]
        .into_iter()
        .flatten()
        .any(|part| contains_needle(part))
        {
            return true;
        }
        if record.fields.is_empty() {
            return false;
        }
        fields_buf.clear();
        if serde_json::to_writer(&mut *fields_buf, &record.fields).is_err() {
            return false;
        }
        if needle.is_ascii() && fields_buf.is_ascii() {
            contains_ascii_ci(fields_buf, needle.as_bytes())
        } else {
            std::str::from_utf8(fields_buf)
                .ok()
                .is_some_and(|s| s.to_lowercase().contains(needle))
        }
    }

    fn limit(&self) -> usize {
        self.limit.unwrap_or(1000).clamp(1, MAX_READ)
    }
}

fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.len() < needle_lower.len() {
        return false;
    }
    let first = needle_lower[0];
    let first_upper = first.to_ascii_uppercase();
    let last_start = haystack.len() - needle_lower.len();
    for i in 0..=last_start {
        let b = haystack[i];
        if (b == first || b == first_upper)
            && haystack[i..i + needle_lower.len()]
                .iter()
                .zip(needle_lower.iter())
                .all(|(h, &n)| h.to_ascii_lowercase() == n)
        {
            return true;
        }
    }
    false
}

fn is_safe_raw_needle(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\' && b != b'[' && b != b']')
        && !"[redacted]".contains(s)
        && !"[local-path]".contains(s)
        && !"[invite]".contains(s)
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.len() < needle.len() {
        return false;
    }
    let first = needle[0];
    let mut i = 0;
    let last_start = haystack.len() - needle.len();
    while i <= last_start {
        if haystack[i] == first && haystack[i..i + needle.len()] == *needle {
            return true;
        }
        i += 1;
    }
    false
}

fn read_file_lines_rev(file: &mut fs::File, mut on_line: impl FnMut(&[u8]) -> bool) -> Result<()> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut pos = file.metadata()?.len();
    let mut carry: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    while pos > 0 {
        let read_len = (pos as usize).min(chunk.len());
        pos -= read_len as u64;
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut chunk[..read_len])?;
        let mut end = read_len;
        while let Some(nl) = chunk[..end].iter().rposition(|&b| b == b'\n') {
            let segment = &chunk[nl + 1..end];
            if carry.is_empty() {
                if !segment.is_empty() && !on_line(segment) {
                    return Ok(());
                }
            } else {
                let mut full = Vec::with_capacity(segment.len() + carry.len());
                full.extend_from_slice(segment);
                full.extend_from_slice(&carry);
                carry.clear();
                if !on_line(&full) {
                    return Ok(());
                }
            }
            end = nl;
        }
        if end > 0 {
            if carry.is_empty() {
                carry.extend_from_slice(&chunk[..end]);
            } else {
                let mut merged = Vec::with_capacity(end + carry.len());
                merged.extend_from_slice(&chunk[..end]);
                merged.extend_from_slice(&carry);
                carry = merged;
            }
        }
    }
    if !carry.is_empty() {
        let _ = on_line(&carry);
    }
    Ok(())
}

/// `node.log` and its rotations in `dir`, oldest first.
pub fn files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = (1..)
        .map(|index| path(dir, index))
        .take_while(|path| path.exists())
        .collect();
    files.reverse();
    files.push(path(dir, 0));
    files
}

/// The newest records in `dir` that match, oldest first. Lines that are not records, such as
/// a text log from before this format, are skipped.
pub fn read(dir: &Path, filter: &Filter) -> Result<Vec<Record>> {
    let limit = filter.limit();
    let lower_text = filter.text.as_deref().map(str::to_lowercase);
    let mut raw_needles: Vec<&[u8]> = Vec::new();
    for field in [
        filter.event.as_deref(),
        filter.trigger.as_deref(),
        filter.conversation_id.as_deref(),
        filter.work_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if is_safe_raw_needle(field) {
            raw_needles.push(field.as_bytes());
        }
    }
    let fallback_secrets = if SINK.get().is_none() {
        let vals = environment_secrets();
        let pat = PatternFilter::build(&vals, 8);
        Some((vals, pat))
    } else {
        None
    };
    let mut kept = Vec::with_capacity(limit.min(1024));
    let mut fields_buf = Vec::new();
    for path in files(dir).into_iter().rev() {
        if kept.len() >= limit {
            break;
        }
        let Ok(mut file) = fs::File::open(&path) else {
            continue;
        };
        read_file_lines_rev(&mut file, |line| {
            if !raw_needles
                .iter()
                .all(|needle| contains_bytes(line, needle))
            {
                return true;
            }
            let text = String::from_utf8_lossy(line);
            let scrubbed = match (SINK.get(), &fallback_secrets) {
                (Some(sink), _) => sink.redact(&text, true),
                (None, Some((vals, pat))) => redact_with_filter(&text, vals, pat, true),
                (None, None) => unreachable!(),
            };
            let Ok(record) = serde_json::from_str::<Record>(&scrubbed) else {
                return true;
            };
            if filter.matches_prepared(&record, lower_text.as_deref(), &mut fields_buf) {
                kept.push(record);
                if kept.len() >= limit {
                    return false;
                }
            }
            true
        })?;
    }
    kept.reverse();
    Ok(kept)
}

/// A record from a browser, the CLI or the coordination Agent, before the Node accepts it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submitted {
    level: Level,
    #[serde(default)]
    event: Option<String>,
    message: String,
    #[serde(default)]
    conversation_id: Option<String>,
    #[serde(default)]
    work_id: Option<String>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    fields: Map<String, Value>,
}

fn submitted(source: Source, sender: &str, value: &Value, now_ms: i64) -> Result<Record> {
    ensure!(
        value.to_string().len() <= MAX_RECORD_BYTES,
        "log record is larger than {MAX_RECORD_BYTES} bytes"
    );
    let input: Submitted = serde_json::from_value(value.clone()).context("invalid log record")?;
    ensure!(!input.message.trim().is_empty(), "log message is empty");
    let name = |text: &str, extra: &str| {
        !text.is_empty()
            && text.len() <= 128
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    if let Some(event) = &input.event {
        ensure!(name(event, "._-"), "invalid log event name");
    }
    for id in [&input.conversation_id, &input.work_id, &input.thread_id]
        .into_iter()
        .flatten()
    {
        ensure!(name(id, "-_.:"), "invalid id in log record");
    }
    let source_name = serde_json::to_value(source)?;
    let mut fields = input.fields;
    // Only the Node counts repeats; a sender cannot claim one.
    for reserved in ["repeated", "first_ms", "last_ms"] {
        fields.remove(reserved);
    }
    // The phone's order and creation time, kept beside the Node's own receipt time.
    for (key, valid) in [
        ("client_seq", fields.get("client_seq").map(Value::is_u64)),
        (
            "client_ts_ms",
            fields.get("client_ts_ms").map(Value::is_i64),
        ),
    ] {
        ensure!(valid != Some(false), "{key} must be an integer");
    }
    // A client's records name the device that authenticated the channel, not one the page claims.
    if matches!(source, Source::Web | Source::Mobile) {
        fields.insert("device_id".to_owned(), Value::String(sender.to_owned()));
    }
    Ok(Record {
        ts_ms: now_ms,
        level: input.level,
        source,
        event: input
            .event
            .unwrap_or_else(|| format!("{}.log", source_name.as_str().unwrap_or("node"))),
        message: input.message,
        conversation_id: input.conversation_id,
        work_id: input.work_id,
        trigger: None,
        thread_id: input.thread_id,
        fields,
    })
}

/// Per-sender budget of submitted records in one-minute windows, and the highest `client_seq` each
/// sender has had written.
#[derive(Default)]
pub struct RateLimit {
    windows: Mutex<HashMap<String, (i64, u32)>>,
    // in memory only; after a Node restart a batch that was in flight when it stopped
    // can be written twice.
    seqs: Mutex<HashMap<String, (u64, i64)>>,
}

impl RateLimit {
    fn take(&self, sender: &str, count: u32, now_ms: i64) -> bool {
        let mut windows = self.windows.lock().expect("log rate limit");
        windows.retain(|_, (start, _)| now_ms - *start < 60_000);
        let (_, used) = windows.entry(sender.to_owned()).or_insert((now_ms, 0));
        if *used + count > RATE_PER_MINUTE {
            return false;
        }
        *used += count;
        true
    }
}

/// Why the Node refused a batch of log records. `code` tells a client whether to drop the batch
/// (`log_rejected`: sending it again cannot change that) or wait a minute (`log_rate_limited`).
#[derive(Debug)]
pub struct Refused {
    pub code: &'static str,
    message: String,
}

impl Refused {
    pub const REJECTED: &str = "log_rejected";
    pub const RATE_LIMITED: &str = "log_rate_limited";

    pub fn rejected(error: impl std::fmt::Display) -> anyhow::Error {
        Self {
            code: Self::REJECTED,
            message: error.to_string(),
        }
        .into()
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Refused {}

/// Accepts a batch from `sender` whole or not at all, and answers `{"accepted":n}`. A record whose
/// `fields.client_seq` is not above the sender's last written one is a resend and is skipped
/// without counting against the budget. When any record is skipped the answer also carries how
/// many as `skipped` and the last number written after this batch as `max_seq`, so a sender whose
/// numbering went back can tell and start above it. Records come in ascending `client_seq`, so the
/// skipped ones are the first `skipped`.
pub fn submit(
    limit: &RateLimit,
    sender: &str,
    source: Source,
    records: &Value,
    now_ms: i64,
) -> Result<Value> {
    let records = (|| {
        let records = records.as_array().context("records must be a list")?;
        ensure!(
            !records.is_empty() && records.len() <= MAX_BATCH,
            "send between 1 and {MAX_BATCH} log records at a time"
        );
        records
            .iter()
            .map(|record| submitted(source, sender, record, now_ms))
            .collect::<Result<Vec<_>>>()
    })()
    .map_err(|error| Refused::rejected(format!("{error:#}")))?;
    let mut seqs = limit.seqs.lock().expect("log sequence");
    seqs.retain(|_, (_, touched)| now_ms.saturating_sub(*touched) < SEQ_TTL_MS);
    let mut last = seqs.get(sender).map(|(seq, _)| *seq);
    let submitted = records.len();
    let records: Vec<_> = records
        .into_iter()
        .filter(
            |record| match record.fields.get("client_seq").and_then(Value::as_u64) {
                Some(seq) if last.is_some_and(|last| seq <= last) => false,
                Some(seq) => {
                    last = Some(seq);
                    true
                }
                None => true,
            },
        )
        .collect();
    let skipped = submitted - records.len();
    // Only a record numbered at or below `last` is skipped, so `last` is set.
    let answer = |accepted: usize| match last {
        Some(max_seq) if skipped > 0 => {
            serde_json::json!({"accepted":accepted,"skipped":skipped,"max_seq":max_seq})
        }
        _ => serde_json::json!({"accepted":accepted}),
    };
    if records.is_empty() {
        tracing::debug!(
            sender,
            max_seq = last,
            "log batch skipped: every client_seq was already written"
        );
        return Ok(answer(0));
    }
    if !limit.take(sender, records.len() as u32, now_ms) {
        return Err(Refused {
            code: Refused::RATE_LIMITED,
            message: "too many log records; try again in a minute".into(),
        }
        .into());
    }
    if let Some(last) = last {
        seqs.insert(sender.to_owned(), (last, now_ms));
        while seqs.len() > MAX_SEQ_SENDERS {
            let Some(oldest) = seqs
                .iter()
                .filter(|(key, _)| key.as_str() != sender)
                .min_by_key(|(_, (_, touched))| *touched)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            seqs.remove(&oldest);
        }
    }
    drop(seqs);
    for record in &records {
        write(record);
    }
    Ok(answer(records.len()))
}

/// Copies a child's stderr into the log line by line, through `emit`, until it closes. More than
/// `max` bytes in all is an error; a longer line is split every 4 KiB.
pub async fn forward_lines(
    stderr: impl tokio::io::AsyncRead + Unpin,
    max: usize,
    mut emit: impl FnMut(&str),
) -> Result<()> {
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _};
    let mut reader = tokio::io::BufReader::new(stderr);
    let (mut total, mut line) = (0, Vec::new());
    loop {
        line.clear();
        let read = (&mut reader)
            .take(4096)
            .read_until(b'\n', &mut line)
            .await?;
        if read == 0 {
            return Ok(());
        }
        total += read;
        ensure!(total <= max, "diagnostic stream exceeded the size limit");
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end();
        if !text.is_empty() {
            emit(text);
        }
    }
}

/// Records one line of a child's stderr at the level the line names, info otherwise.
pub fn child_line(source: Source, event: &str, line: &str, thread_id: Option<&str>) {
    let source = match source {
        Source::Codex => "codex",
        _ => "node",
    };
    let words = || line.split(|c: char| !c.is_ascii_alphabetic());
    if words().any(|word| word == "ERROR") {
        tracing::error!(source, event, thread_id, "{line}");
    } else if words().any(|word| word == "WARN") {
        tracing::warn!(source, event, thread_id, "{line}");
    } else {
        tracing::info!(source, event, thread_id, "{line}");
    }
}

/// A Codex thread id mentioned in a line of App Server output, such as `thread_id=…`.
pub fn thread_hint(line: &str) -> Option<String> {
    let after = &line[line.find("thread_id")? + "thread_id".len()..];
    let id: String = after
        .trim_start_matches(|c: char| "=\":{ ".contains(c))
        .chars()
        .take_while(|c| c.is_ascii_hexdigit() || *c == '-')
        .collect();
    (id.len() >= 8).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scratch(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn record(ts_ms: i64, level: Level, source: Source, message: &str) -> Record {
        Record {
            ts_ms,
            level,
            source,
            event: "test".into(),
            message: message.into(),
            conversation_id: None,
            work_id: None,
            trigger: None,
            thread_id: None,
            fields: Map::new(),
        }
    }

    #[test]
    fn private_paths_keep_escaped_quotes_and_nested_suffixes_readable() {
        let root = std::env::temp_dir().join(format!("redaction-{}", uuid::Uuid::new_v4()));
        let nested = root.join("资料 \"draft\"");
        add_private_path(&root);
        add_private_path(&nested);
        add_private_path(&nested);

        let message = format!("{} at {}/file", nested.display(), root.display());
        let expected = "[local-path] at [local-path]/file";
        assert_eq!(redact(&message, &[]), expected);
        let json = serde_json::to_string(&message).unwrap();
        let scrubbed = redact(&json, &[]);
        assert_eq!(serde_json::from_str::<String>(&scrubbed).unwrap(), expected);
    }

    #[test]
    fn raw_path_must_not_consume_a_json_delimiter() {
        let dir = scratch("log-delimiter");
        let sink = Sink::open(&dir, MAX_FILE_BYTES, KEEP_FILES).unwrap();
        let root = if cfg!(windows) {
            r"C:\fixtures"
        } else {
            "/fixtures"
        };
        let stem = format!("{root}/draft-{}", uuid::Uuid::new_v4());
        let quoted = format!("{stem}\"");
        add_private_path(Path::new(&quoted));
        sink.write(&record(1, Level::Info, Source::Node, &stem));
        sink.write(&record(2, Level::Info, Source::Node, &quoted));
        let escaped = serde_json::to_string(&quoted).unwrap();
        let mut debug = record(3, Level::Info, Source::Node, &escaped);
        debug.fields.insert("nested".into(), json!([escaped]));
        sink.write(&debug);
        let lines = fs::read_to_string(dir.join(FILE)).unwrap();
        assert_eq!(lines.matches("[local-path]").count(), 3);
        let back = read(&dir, &Filter::default()).unwrap();
        assert_eq!(back.len(), 3);
        assert_eq!(back[2].message, r#""[local-path]""#);
        assert_eq!(back[2].fields["nested"], json!([r#""[local-path]""#]));
        assert_eq!(back[0].message, stem);
        assert_eq!(back[1].message, "[local-path]");
        sink.close(&dir).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn redaction_blanks_secrets_invites_and_bearers_in_written_lines() {
        let token = "ab".repeat(32);
        assert_eq!(
            redact(
                &format!("join vibeface://join/vibeface1qq2ww3 failed; token {token}."),
                std::slice::from_ref(&token)
            ),
            "join vibeface://join/[invite] failed; token [redacted]."
        );
        assert_eq!(
            redact("Authorization: Bearer sk.abc-123/x= ok", &[]),
            "Authorization: Bearer [redacted] ok"
        );
        let private_project = std::env::temp_dir()
            .join(format!(
                "vibeface-private-redaction-{}",
                uuid::Uuid::new_v4()
            ))
            .join("project");
        add_private_path(&private_project);
        let private_message = format!("failed at {}/src/lib.rs", private_project.display());
        assert_eq!(
            redact(&private_message, &[]),
            "failed at [local-path]/src/lib.rs"
        );
        assert_eq!(
            redact(
                &format!("{token} Bearer abc-test vibeface1fixture"),
                std::slice::from_ref(&token)
            ),
            "[redacted] Bearer [redacted] [invite]"
        );
        let nested = private_project.join(r"nested\fixture");
        add_private_path(&nested);
        assert_eq!(
            redact(&serde_json::to_string(&nested).unwrap(), &[]),
            r#""[local-path]""#
        );
        let dir = scratch("log-redact");
        let sink = Sink::open(&dir, MAX_FILE_BYTES, 2).unwrap();
        sink.add_secret("model-key-1234567890");
        let mut leaked = record(1, Level::Info, Source::Web, "key model-key-1234567890");
        leaked.fields.insert(
            "link".into(),
            json!("vibeface://join/vibeface1secretticket"),
        );
        sink.write(&leaked);
        let text = fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(!text.contains("model-key-1234567890") && !text.contains("vibeface1"));
        let back = read(&dir, &Filter::default()).unwrap();
        assert_eq!(back[0].message, "key [redacted]");
        assert_eq!(back[0].fields["link"], "vibeface://join/[invite]");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rotation_keeps_the_newest_n_files_under_the_size_limit() {
        let dir = scratch("log-rotate");
        let sink = Sink::open(&dir, 400, 3).unwrap();
        for index in 0..60 {
            sink.write(&record(
                index,
                Level::Info,
                Source::Node,
                &format!("line {index:02}"),
            ));
        }
        let names: Vec<_> = files(&dir);
        assert_eq!(names.len(), 3, "the current file and two rotations");
        assert!(!path(&dir, 3).exists());
        for file in &names {
            assert!(fs::metadata(file).unwrap().len() <= 400);
        }
        let kept = read(&dir, &Filter::default()).unwrap();
        assert_eq!(kept.last().unwrap().message, "line 59");
        assert!(kept.first().unwrap().ts_ms > 0, "the oldest lines are gone");
        let stamps: Vec<_> = kept.iter().map(|record| record.ts_ms).collect();
        assert!(
            stamps.windows(2).all(|pair| pair[1] == pair[0] + 1),
            "read oldest first, without gaps"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn repeats_within_a_window_become_one_counted_line() {
        let dir = scratch("log-repeat");
        let sink = Sink::open(&dir, MAX_FILE_BYTES, 2).unwrap();
        let wake = |ts_ms| record(ts_ms, Level::Warn, Source::Node, "wake failed");
        let mut tagged = wake(3_000);
        tagged.conversation_id = Some("c1".into());
        let mut browser = wake(4_000);
        browser.source = Source::Web;
        let mut detailed = wake(5_000);
        detailed.event = "wake.detail".into();
        detailed.fields.insert("error".into(), json!("offline"));
        let other = |ts_ms, event: &str, message| {
            let mut record = record(ts_ms, Level::Warn, Source::Node, message);
            record.event = event.into();
            record
        };
        for written in [
            wake(1_000),
            other(2_000, "reconcile", "reconcile pending"),
            wake(2_500),
            tagged,
            browser,
            detailed,
            wake(6_000),
            wake(59_000),
        ] {
            sink.write(&written);
        }
        let lines = || -> Vec<(i64, String, Value)> {
            read(&dir, &Filter::default())
                .unwrap()
                .into_iter()
                .map(|record| {
                    let rest = json!([record.source, record.conversation_id, record.fields]);
                    (record.ts_ms, record.message, rest)
                })
                .collect()
        };
        let line = |ts_ms: i64, message: &str, fields: Value| {
            (ts_ms, message.to_owned(), json!(["node", null, fields]))
        };
        let first = vec![
            line(1_000, "wake failed", json!({})),
            line(2_000, "reconcile pending", json!({})),
            (3_000, "wake failed".to_owned(), json!(["node", "c1", {}])),
            (4_000, "wake failed".to_owned(), json!(["web", null, {}])),
            line(5_000, "wake failed", json!({"error":"offline"})),
        ];
        assert_eq!(
            lines(),
            first,
            "copies are held; a record that differs in any part is written"
        );

        // The window ends 60 s after the first line: its three copies are counted in one line.
        sink.write(&other(61_500, "turn", "turn started"));
        assert_eq!(
            lines()[first.len()..],
            [
                line(
                    61_500,
                    "wake failed",
                    json!({"repeated":3,"first_ms":2_500,"last_ms":59_000})
                ),
                line(61_500, "turn started", json!({})),
            ]
        );
        // The count line opens the next window, so a record that keeps coming is one line each.
        sink.write(&wake(62_000));
        sink.write(&wake(70_000));
        assert_eq!(lines().len(), first.len() + 2);

        // Stopping writes what is still held, once.
        sink.settle(80_000, true);
        sink.settle(80_000, true);
        assert_eq!(
            lines()[first.len() + 2..],
            [line(
                80_000,
                "wake failed",
                json!({"repeated":2,"first_ms":62_000,"last_ms":70_000})
            )]
        );
        sink.write(&wake(81_000));
        assert_eq!(lines().last().unwrap().0, 81_000, "written anew after it");

        // A window without copies is forgotten, and no more than MAX_REPEATS are open at once.
        sink.settle(200_000, false);
        assert!(sink.repeats.lock().unwrap().is_empty());
        for index in 0..MAX_REPEATS as i64 + 10 {
            let mut distinct = record(
                300_000 + index,
                Level::Info,
                Source::Node,
                &format!("distinct {index}"),
            );
            distinct.event = format!("distinct.{index}");
            sink.write(&distinct);
            sink.write(&distinct);
        }
        assert_eq!(sink.repeats.lock().unwrap().len(), MAX_REPEATS);
        let gave_way: Vec<_> = lines()
            .into_iter()
            .filter(|(_, _, rest)| rest[2]["repeated"] == 1)
            .map(|(_, message, _)| message)
            .collect();
        assert_eq!(
            gave_way.len(),
            10,
            "the oldest gives way and keeps its count"
        );
        assert_eq!(gave_way[0], "distinct 0");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_sender_cannot_claim_a_repeat_count() {
        let value = json!({"level":"warn","message":"m","fields":{"repeated":9,"first_ms":1,"last_ms":2,"kept":true}});
        let record = submitted(Source::Web, "device", &value, 5).unwrap();
        assert_eq!(
            record.fields,
            *json!({"kept":true,"device_id":"device"})
                .as_object()
                .unwrap()
        );
    }

    #[test]
    fn a_state_that_flips_back_is_written_when_it_comes() {
        let dir = scratch("log-flip");
        let sink = Sink::open(&dir, MAX_FILE_BYTES, 2).unwrap();
        let peer = |ts_ms, event: &str| {
            let mut record = record(ts_ms, Level::Info, Source::Node, event);
            record.event = event.into();
            record.fields.insert("peer".into(), json!("x"));
            record
        };
        for (ts_ms, event) in [
            (1_000, "peer.offline"),
            (2_000, "peer.online"),
            (3_000, "peer.offline"),
            (4_000, "peer.online"),
        ] {
            sink.write(&peer(ts_ms, event));
        }
        sink.settle(100_000, true);
        let lines: Vec<_> = read(&dir, &Filter::default())
            .unwrap()
            .into_iter()
            .map(|record| {
                (
                    record.ts_ms,
                    record.event,
                    record.fields.contains_key("repeated"),
                )
            })
            .collect();
        assert_eq!(
            lines,
            [
                (1_000, "peer.offline".to_owned(), false),
                (2_000, "peer.online".to_owned(), false),
                (3_000, "peer.offline".to_owned(), false),
                (4_000, "peer.online".to_owned(), false),
            ],
            "every change is written when it comes and none is counted"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn records_from_browsers_agents_and_the_cli_are_merged_too() {
        let dir = scratch("log-repeat-sources");
        let sink = Sink::open(&dir, MAX_FILE_BYTES, 2).unwrap();
        let sources = [Source::Web, Source::Agent, Source::Cli];
        for ts_ms in [1_000, 2_000, 3_000] {
            for source in sources {
                sink.write(&record(ts_ms, Level::Warn, source, "rpc failed"));
            }
        }
        sink.settle(4_000, true);
        let written: Vec<_> = read(&dir, &Filter::default())
            .unwrap()
            .into_iter()
            .map(|record| (record.source, record.fields.get("repeated").cloned()))
            .collect();
        let counted = sources.map(|source| (source, Some(json!(2))));
        assert_eq!(
            written,
            [sources.map(|source| (source, None)), counted].concat()
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_default_filter_hides_iroh_handshake_warnings_and_keeps_the_rest() {
        use tracing_subscriber::prelude::*;
        let dir = scratch("log-default-filter");
        let sink = Arc::new(Sink::open(&dir, MAX_FILE_BYTES, 2).unwrap());
        let subscriber = tracing_subscriber::registry()
            .with(tracing_subscriber::EnvFilter::new(default_filter(false)))
            .with(Layer { sink });
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(target: "iroh::protocol", "Ignoring connection: accepting failed");
            tracing::warn!(target: "iroh_gossip::net", "dial failed: timed out");
            tracing::warn!(target: "iroh_gossip::net::util", "message too large, dropped");
            tracing::error!(target: "iroh::protocol", "an error stays");
            tracing::warn!(target: "iroh::socket", "another library's warning stays");
            tracing::info!(target: "iroh::socket", "library info was never shown");
            tracing::warn!(target: "vibeface_core::runtime::triage", event = "triage.wake_failed", "ours stays");
            tracing::info!(target: "vibeface_core::runtime", event = "node.started", "ours stays");
        });
        let events: Vec<_> = read(&dir, &Filter::default())
            .unwrap()
            .into_iter()
            .map(|record| record.event)
            .collect();
        assert_eq!(
            events,
            [
                "iroh_gossip::net::util",
                "iroh::protocol",
                "iroh::socket",
                "triage.wake_failed",
                "node.started"
            ]
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_turn_span_tags_every_line_with_its_trigger() {
        use tracing_subscriber::prelude::*;
        let dir = scratch("log-trigger-span");
        let sink = Arc::new(Sink::open(&dir, MAX_FILE_BYTES, 2).unwrap());
        let subscriber = tracing_subscriber::registry().with(Layer { sink });
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("agent_turn", trigger = tracing::field::Empty);
            let _entered = span.enter();
            span.record("trigger", "message:m1");
            tracing::info!(
                event = "provider.stage.finished",
                elapsed_ms = 3.0,
                "inside"
            );
            drop(_entered);
            tracing::info!(event = "outside", "outside");
        });
        let filter = Filter {
            trigger: Some("message:m1".into()),
            ..Filter::default()
        };
        let records = read(&dir, &filter).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].event, "provider.stage.finished");
        assert!(!records[0].fields.contains_key("trigger"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn filters_combine_time_level_source_ids_and_text() {
        let dir = scratch("log-filter");
        let sink = Sink::open(&dir, MAX_FILE_BYTES, 2).unwrap();
        let mut tagged = record(20, Level::Warn, Source::Codex, "turn stalled");
        tagged.conversation_id = Some("c1".into());
        tagged.work_id = Some("w1".into());
        tagged
            .fields
            .insert("detail".into(), json!("Socket Closed"));
        for written in [
            record(10, Level::Error, Source::Web, "uncaught TypeError"),
            tagged,
            record(30, Level::Info, Source::Codex, "turn started"),
            record(40, Level::Debug, Source::Node, "noise"),
        ] {
            sink.write(&written);
        }
        fs::write(path(&dir, 1), "plain text from an old version\n").unwrap();
        let messages = |filter: Filter| -> Vec<String> {
            read(&dir, &filter)
                .unwrap()
                .into_iter()
                .map(|record| record.message)
                .collect()
        };
        assert_eq!(messages(Filter::default()).len(), 4);
        assert_eq!(
            messages(Filter {
                level: Some(Level::Warn),
                ..Default::default()
            }),
            ["uncaught TypeError", "turn stalled"]
        );
        assert_eq!(
            messages(Filter {
                sources: vec![Source::Codex],
                ..Default::default()
            }),
            ["turn stalled", "turn started"]
        );
        assert_eq!(
            messages(Filter {
                since_ms: Some(20),
                until_ms: Some(30),
                ..Default::default()
            }),
            ["turn stalled", "turn started"]
        );
        assert_eq!(
            messages(Filter {
                conversation_id: Some("c1".into()),
                ..Default::default()
            }),
            ["turn stalled"]
        );
        assert_eq!(
            messages(Filter {
                work_id: Some("w2".into()),
                ..Default::default()
            }),
            Vec::<String>::new()
        );
        assert_eq!(
            messages(Filter {
                text: Some("socket closed".into()),
                ..Default::default()
            }),
            ["turn stalled"]
        );
        assert_eq!(
            messages(Filter {
                limit: Some(2),
                ..Default::default()
            }),
            ["turn started", "noise"]
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn browser_records_name_the_authenticated_device() {
        let claimed = json!({"level":"warn","event":"web.rpc_failed","message":"m","fields":{"device_id":"spoof","origin":"http://127.0.0.1:4791"}});
        let record = submitted(Source::Web, "browser-1", &claimed, 0).unwrap();
        assert_eq!(record.fields["device_id"], "browser-1");
        assert_eq!(record.fields["origin"], "http://127.0.0.1:4791");
        let cli = json!({"level":"info","message":"m"});
        let record = submitted(Source::Cli, "local-Cli", &cli, 0).unwrap();
        assert!(!record.fields.contains_key("device_id"));
    }

    #[test]
    fn submissions_are_bounded_validated_and_rate_limited() {
        let limit = RateLimit::default();
        let ok = json!({"level":"error","event":"web.uncaught","message":"boom","conversation_id":"c-1"});
        assert_eq!(
            submit(&limit, "a", Source::Web, &json!([ok]), 0).unwrap(),
            json!({"accepted":1})
        );
        let code =
            |error: anyhow::Error| error.downcast_ref::<Refused>().map(|refused| refused.code);
        let big = json!({"level":"info","message":"x".repeat(MAX_RECORD_BYTES)});
        for rejected in [
            json!([big]),
            json!([]),
            json!(vec![ok.clone(); MAX_BATCH + 1]),
            json!([{"level":"loud","message":"x"}]),
            json!([{"level":"info","message":"x","event":"has space"}]),
            json!([{"level":"info","message":"x","conversation_id":"../etc"}]),
            json!([{"level":"info","message":"x","source":"node"}]),
        ] {
            assert_eq!(
                submit(&limit, "a", Source::Web, &rejected, 0)
                    .err()
                    .and_then(code),
                Some(Refused::REJECTED),
                "{rejected}"
            );
        }
        let batch = json!(vec![ok.clone(); MAX_BATCH]);
        let accepted = (0..RATE_PER_MINUTE as usize / MAX_BATCH + 1)
            .filter(|_| submit(&limit, "a", Source::Web, &batch, 1).is_ok())
            .count();
        assert_eq!(
            1 + accepted * MAX_BATCH,
            1 + (RATE_PER_MINUTE as usize - 1) / MAX_BATCH * MAX_BATCH
        );
        assert_eq!(
            submit(&limit, "a", Source::Web, &batch, 1)
                .err()
                .and_then(code),
            Some(Refused::RATE_LIMITED)
        );
        assert!(
            submit(&limit, "b", Source::Web, &json!([ok]), 1).is_ok(),
            "per sender"
        );
        assert!(
            submit(&limit, "a", Source::Web, &json!([ok]), 60_001).is_ok(),
            "a new minute"
        );
    }

    #[test]
    fn phone_records_skip_resent_sequence_numbers() {
        let limit = RateLimit::default();
        let seq = |n: u64| json!({"level":"info","event":"mobile.connection","message":"m","fields":{"client_seq":n,"client_ts_ms":5}});
        let record = submitted(Source::Mobile, "phone-1", &seq(1), 9).unwrap();
        assert_eq!(record.source, Source::Mobile);
        assert_eq!(record.fields["device_id"], "phone-1");
        assert_eq!(
            (record.ts_ms, record.fields["client_ts_ms"].clone()),
            (9, json!(5))
        );
        let send =
            |sender, batch: Value| submit(&limit, sender, Source::Mobile, &batch, 0).unwrap();
        assert_eq!(
            send("phone-1", json!([seq(1), seq(2)])),
            json!({"accepted":2})
        );
        assert_eq!(
            send("phone-1", json!([seq(1), seq(2), seq(3)])),
            json!({"accepted":1,"skipped":2,"max_seq":3}),
            "only the new one, and how many were skipped below which number"
        );
        assert_eq!(
            send("phone-1", json!([seq(1), seq(3)])),
            json!({"accepted":0,"skipped":2,"max_seq":3}),
            "a wholly skipped batch names the last written number"
        );
        assert_eq!(send("phone-1", json!([seq(4)])), json!({"accepted":1}));
        assert_eq!(
            send("phone-2", json!([seq(1)])),
            json!({"accepted":1}),
            "per sender"
        );
        for bad in [json!(-1), json!("7"), json!(1.5)] {
            let record = json!({"level":"info","message":"m","fields":{"client_seq":bad}});
            assert!(submit(&limit, "phone-1", Source::Mobile, &json!([record]), 0).is_err());
        }
    }

    #[test]
    fn thread_hints_read_app_server_spans() {
        assert_eq!(
            thread_hint("WARN session{thread_id=0199a2b3-c4d5-7e6f} stream error").as_deref(),
            Some("0199a2b3-c4d5-7e6f")
        );
        assert_eq!(thread_hint("no ids here"), None);
    }

    #[test]
    fn push_secret_deduplicates_caps_and_keeps_pinned_env_secrets() {
        let mut secrets = vec!["env-secret-1".to_owned()];
        for i in 0..10 {
            push_secret(&mut secrets, 1, &format!("runtime-secret-{i:02}"), 4);
        }
        assert_eq!(secrets.len(), 4);
        assert_eq!(secrets[0], "env-secret-1");
        assert!(secrets.contains(&"runtime-secret-09".to_owned()));
        assert!(!secrets.contains(&"runtime-secret-00".to_owned()));
        // Re-adding an existing runtime secret deduplicates without growing.
        push_secret(&mut secrets, 1, "runtime-secret-09", 4);
        assert_eq!(secrets.len(), 4);
    }

    #[test]
    fn rate_limit_seqs_prunes_expired_and_caps_senders() {
        let limit = RateLimit::default();
        let rec = json!([{"level":"info","message":"m","fields":{"client_seq":1}}]);
        submit(&limit, "expired-sender", Source::Mobile, &rec, 0).unwrap();
        submit(&limit, "fresh-sender", Source::Mobile, &rec, SEQ_TTL_MS + 1).unwrap();
        let seqs = limit.seqs.lock().unwrap();
        assert!(!seqs.contains_key("expired-sender"));
        assert!(seqs.contains_key("fresh-sender"));
        drop(seqs);
        for i in 0..(MAX_SEQ_SENDERS + 10) {
            submit(
                &limit,
                &format!("sender-{i:04}"),
                Source::Mobile,
                &rec,
                SEQ_TTL_MS + 10 + i as i64,
            )
            .unwrap();
        }
        assert!(limit.seqs.lock().unwrap().len() <= MAX_SEQ_SENDERS);
    }
}
