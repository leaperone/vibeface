use anyhow::{Context, Result, bail, ensure};
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{LocalNode, data_dir, default_data_dir, now_ms, post_local};

const LOG_FILE: &str = "node.log";
const MAX_LOG_RECORD: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ValueEnum, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub(super) enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ValueEnum, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum LogSource {
    Node,
    Web,
    Agent,
    Cli,
    Codex,
    Desktop,
    Mobile,
}

/// Who writes a record with `vibeface log`: the local Node takes only these two from the CLI.
#[derive(Clone, Copy, Debug, Serialize, ValueEnum, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum WriteSource {
    Agent,
    Cli,
}

#[derive(Args)]
pub(super) struct LogRecord {
    /// Log severity.
    level: LogLevel,
    /// Log message.
    message: String,
    /// Conversation ID.
    #[arg(long, env = "VIBEFACE_NODE_CONVERSATION")]
    conversation: Option<String>,
    /// Work ID.
    #[arg(long)]
    work: Option<String>,
    /// Provider thread ID.
    #[arg(long)]
    thread: Option<String>,
    /// Structured event name.
    #[arg(long)]
    event: Option<String>,
    /// Who writes the record; agent when VIBEFACE_TRIAGE_URL is set, otherwise cli.
    #[arg(long)]
    source: Option<WriteSource>,
    #[command(flatten)]
    local: LocalNode,
}

#[derive(Args)]
pub(super) struct Logs {
    /// Node data directory.
    #[arg(long, env = "VIBEFACE_DATA_DIR", value_parser = data_dir, default_value_os_t = default_data_dir())]
    data_dir: PathBuf,
    /// Earliest timestamp or relative age, such as 10m.
    #[arg(long)]
    since: Option<String>,
    /// Log severity.
    #[arg(long)]
    level: Option<LogLevel>,
    /// Log source. Repeat to include multiple sources.
    #[arg(long)]
    source: Vec<LogSource>,
    /// Conversation ID.
    #[arg(long)]
    conversation: Option<String>,
    /// Work ID.
    #[arg(long)]
    work: Option<String>,
    /// Turn trigger, such as message:<id>.
    #[arg(long)]
    trigger: Option<String>,
    /// Keep records containing this text.
    #[arg(long)]
    grep: Option<String>,
    /// Maximum number of records to show.
    #[arg(long, default_value_t = 200)]
    limit: usize,
    /// Follow new complete records.
    #[arg(short, long)]
    follow: bool,
    /// Print machine-readable JSON.
    #[arg(long)]
    json: bool,
}

pub(super) async fn log_record(options: LogRecord) -> Result<()> {
    let source = options
        .source
        .unwrap_or(if std::env::var_os("VIBEFACE_TRIAGE_URL").is_some() {
            WriteSource::Agent
        } else {
            WriteSource::Cli
        });
    let body = json!({"source":source,"records":[{"level":options.level,"message":options.message,"event":options.event,"conversation_id":options.conversation,"work_id":options.work,"thread_id":options.thread}]});
    post_local(&options.local, "/api/log", &body, Duration::from_secs(10)).await?;
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct LogValue {
    pub(super) ts_ms: i64,
    pub(super) level: LogLevel,
    source: LogSource,
    pub(super) event: String,
    message: String,
    #[serde(default)]
    pub(super) conversation_id: Option<String>,
    #[serde(default)]
    work_id: Option<String>,
    #[serde(default)]
    pub(super) trigger: Option<String>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    pub(super) fields: serde_json::Map<String, Value>,
}

fn log_matches(record: &LogValue, options: &Logs, since: Option<i64>) -> bool {
    let needle = options.grep.as_deref().map(str::to_lowercase);
    let mut fields_buf = Vec::new();
    log_matches_prepared(record, options, since, needle.as_deref(), &mut fields_buf)
}

fn log_matches_prepared(
    record: &LogValue,
    options: &Logs,
    since: Option<i64>,
    needle: Option<&str>,
    fields_buf: &mut Vec<u8>,
) -> bool {
    let same = |want: &Option<String>, have: &Option<String>| {
        want.as_ref().is_none_or(|want| have.as_ref() == Some(want))
    };
    if !(since.is_none_or(|since| record.ts_ms >= since)
        && options.level.is_none_or(|level| record.level >= level)
        && (options.source.is_empty() || options.source.contains(&record.source))
        && same(&options.conversation, &record.conversation_id)
        && same(&options.work, &record.work_id)
        && same(&options.trigger, &record.trigger))
    {
        return false;
    }
    let Some(needle) = needle else {
        return true;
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
    .any(|part| part.to_lowercase().contains(needle))
    {
        return true;
    }
    fields_buf.clear();
    if serde_json::to_writer(&mut *fields_buf, &record.fields).is_err() {
        return false;
    }
    std::str::from_utf8(fields_buf)
        .ok()
        .is_some_and(|s| s.to_lowercase().contains(needle))
}

pub(super) async fn logs(options: Logs) -> Result<()> {
    let current = options.data_dir.join(LOG_FILE);
    ensure!(
        current.exists(),
        "no Node log in {}; start the Node with this --data-dir first",
        options.data_dir.display()
    );
    let since = options.since.as_deref().map(since_ms).transpose()?;
    let print = |record: &LogValue| -> Result<()> {
        let line = if options.json {
            serde_json::to_string(record)?
        } else {
            log_line(record)
        };
        let mut out = std::io::stdout().lock();
        if writeln!(out, "{line}").is_err() {
            std::process::exit(0);
        }
        Ok(())
    };
    let limit = options.limit.max(1);
    let needle = options.grep.as_deref().map(str::to_lowercase);
    let mut fields_buf = Vec::new();
    let mut records = Vec::with_capacity(limit.min(1024));
    for path in log_files(&options.data_dir).into_iter().rev() {
        if records.len() >= limit {
            break;
        }
        let mut file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        read_lines_rev(&mut file, |line| {
            if line.len() <= MAX_LOG_RECORD
                && let Ok(record) = serde_json::from_slice::<LogValue>(line)
                && log_matches_prepared(
                    &record,
                    &options,
                    since,
                    needle.as_deref(),
                    &mut fields_buf,
                )
            {
                records.push(record);
                if records.len() >= limit {
                    return false;
                }
            }
            true
        })?;
    }
    records.reverse();
    for record in &records {
        print(record)?;
    }
    if !options.follow {
        return Ok(());
    }
    let mut offset = fs::metadata(&current).map(|m| m.len()).unwrap_or(0);
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let Some(len) = fs::metadata(&current).ok().map(|m| m.len()) else {
            continue;
        };
        if len < offset {
            offset = 0;
        }
        if len == offset {
            continue;
        }
        let mut file = fs::File::open(&current)?;
        file.seek(SeekFrom::Start(offset))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let complete = bytes
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |at| at + 1);
        offset += complete as u64;
        for line in bytes[..complete].split(|byte| *byte == b'\n') {
            if line.len() <= MAX_LOG_RECORD
                && let Ok(record) = serde_json::from_slice::<LogValue>(line)
                && log_matches(&record, &options, since)
            {
                print(&record)?;
            }
        }
    }
}

fn read_lines_rev(file: &mut fs::File, mut on_line: impl FnMut(&[u8]) -> bool) -> Result<bool> {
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
                    return Ok(false);
                }
            } else {
                let mut full = Vec::with_capacity(segment.len() + carry.len());
                full.extend_from_slice(segment);
                full.extend_from_slice(&carry);
                carry.clear();
                if !on_line(&full) {
                    return Ok(false);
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
    if !carry.is_empty() && !on_line(&carry) {
        return Ok(false);
    }
    Ok(true)
}

/// Every parseable record of `node.log` and its rotated files, oldest file first.
pub(super) fn each_record(dir: &Path, mut visit: impl FnMut(LogValue)) -> Result<()> {
    for path in log_files(dir) {
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for line in std::io::BufReader::new(file).split(b'\n') {
            let line = line?;
            if line.len() <= MAX_LOG_RECORD
                && let Ok(record) = serde_json::from_slice::<LogValue>(&line)
            {
                visit(record);
            }
        }
    }
    Ok(())
}

fn log_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for index in (1..=4).rev() {
        let path = dir.join(format!("{LOG_FILE}.{index}"));
        if path.exists() {
            files.push(path);
        }
    }
    files.push(dir.join(LOG_FILE));
    files
}

fn log_line(record: &LogValue) -> String {
    let mut line = format!(
        "{} {:<5} {:<6} {} {}",
        utc_time(record.ts_ms),
        format!("{:?}", record.level).to_uppercase(),
        format!("{:?}", record.source).to_lowercase(),
        record.event,
        record.message
    );
    for (name, id) in [
        ("conversation", &record.conversation_id),
        ("work", &record.work_id),
        ("thread", &record.thread_id),
        ("trigger", &record.trigger),
    ] {
        if let Some(id) = id {
            line.push_str(&format!(" {name}={id}"));
        }
    }
    if !record.fields.is_empty() {
        line.push(' ');
        line.push_str(&Value::Object(record.fields.clone()).to_string());
    }
    line
}

fn utc_time(ms: i64) -> String {
    let (days, rest) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3_600_000,
        rest / 60_000 % 60,
        rest / 1000 % 60,
        rest % 1000
    )
}

pub(super) fn since_ms(text: &str) -> Result<i64> {
    let trimmed = text.trim();
    let number_end = trimmed.trim_end_matches(char::is_alphabetic).len();
    let (number, unit) = trimmed.split_at(number_end);
    let number: i64 = number
        .parse()
        .context("--since is like 30m, 2h, 1d or a time in ms")?;
    let unit_ms = match unit {
        "" => return Ok(number),
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => bail!("--since unit is s, m, h or d"),
    };
    Ok(now_ms() - number * unit_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> Logs {
        Logs {
            data_dir: PathBuf::from("/tmp/vibeface-logs-test"),
            since: None,
            level: None,
            source: Vec::new(),
            conversation: None,
            work: None,
            trigger: None,
            grep: None,
            limit: 200,
            follow: false,
            json: false,
        }
    }

    #[test]
    fn since_ms_accepts_absolute_and_relative_values() {
        assert_eq!(since_ms(" 123 ").unwrap(), 123);
        let before = now_ms();
        let value = since_ms("2s").unwrap();
        let after = now_ms();
        assert!((before - 2_000..=after - 1_900).contains(&value));
        assert!(since_ms("1x").is_err());
    }

    #[test]
    fn filtering_and_human_formatting_keep_structured_fields() {
        let record = LogValue {
            ts_ms: 0,
            level: LogLevel::Error,
            source: LogSource::Cli,
            event: "request".into(),
            message: "Hello world".into(),
            conversation_id: Some("conversation-1".into()),
            work_id: Some("work-1".into()),
            trigger: None,
            thread_id: None,
            fields: serde_json::Map::from_iter([(String::from("attempt"), Value::from(2))]),
        };
        let mut filters = options();
        filters.level = Some(LogLevel::Warn);
        filters.source = vec![LogSource::Cli];
        filters.grep = Some("HELLO".into());
        filters.conversation = Some("conversation-1".into());
        assert!(log_matches(&record, &filters, Some(0)));
        assert_eq!(
            log_line(&record),
            "1970-01-01T00:00:00.000Z ERROR cli    request Hello world conversation=conversation-1 work=work-1 {\"attempt\":2}"
        );
    }

    #[test]
    fn grep_matches_trigger_and_each_record_skips_missing_files() {
        let record = LogValue {
            ts_ms: 0,
            level: LogLevel::Info,
            source: LogSource::Node,
            event: "agent.turn.started".into(),
            message: "started".into(),
            conversation_id: None,
            work_id: None,
            trigger: Some("message:m-42".into()),
            thread_id: None,
            fields: serde_json::Map::new(),
        };
        let mut filters = options();
        filters.grep = Some("M-42".into());
        assert!(log_matches(&record, &filters, None));

        let missing =
            std::env::temp_dir().join(format!("vibeface-missing-{}", uuid::Uuid::new_v4()));
        let mut seen = 0;
        each_record(&missing, |_| seen += 1).unwrap();
        assert_eq!(seen, 0);
    }
}
