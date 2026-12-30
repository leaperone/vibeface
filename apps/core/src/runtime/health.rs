//! Minimal operational log reader and node health snapshot.
use super::Runtime;
use crate::clock::now_ms;
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{collections::VecDeque, io::BufReader, path::Path};
use vibeface_bridge::platform::privatefs;

pub(crate) const MAX_LOG_READ: usize = 500;
const MAX_LOG_LINE_BYTES: usize = 256 * 1024;
const MAX_LOG_SCAN_ENTRIES: usize = 2_000_000;

pub(crate) struct HealthState {
    started_at_ms: i64,
}

impl HealthState {
    #[allow(dead_code)]
    pub(crate) fn new(started_at_ms: i64) -> Self {
        Self { started_at_ms }
    }

    pub(crate) fn started_at_ms(&self) -> i64 {
        self.started_at_ms
    }
}

/// Reads one line up to `max_bytes`, discarding any remainder past the cap until the next `\n`.
fn read_bounded_line(
    reader: &mut impl std::io::BufRead,
    buf: &mut Vec<u8>,
) -> std::io::Result<bool> {
    buf.clear();
    let mut overflowed = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(!buf.is_empty() || overflowed);
        }
        let (consume, found_newline) = match available.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (available.len(), false),
        };
        if !overflowed {
            let chunk = &available[..consume];
            let remaining = MAX_LOG_LINE_BYTES.saturating_sub(buf.len());
            if chunk.len() <= remaining {
                buf.extend_from_slice(chunk);
            } else {
                buf.extend_from_slice(&chunk[..remaining]);
                overflowed = true;
            }
        }
        reader.consume(consume);
        if found_newline {
            return Ok(true);
        }
    }
}

pub(crate) fn read_logs(data_dir: &Path, query: &Value) -> Result<Value> {
    let limit = query["limit"]
        .as_u64()
        .unwrap_or(100)
        .clamp(1, MAX_LOG_READ as u64) as usize;
    let level_filter = query["level"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let source_filter = query["source"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let event_filter = query["event"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let grep = query["grep"]
        .as_str()
        .or_else(|| query["contains"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let since_ms = query["since_ms"].as_i64();
    let until_ms = query["until_ms"].as_i64();

    let path = data_dir.join("node.log");
    let Ok(file) = privatefs::open_no_follow(&path) else {
        return Ok(json!({ "entries": [], "total": 0 }));
    };
    let Ok(meta) = file.metadata() else {
        return Ok(json!({ "entries": [], "total": 0 }));
    };
    if !privatefs::is_plain_file(&meta) {
        return Ok(json!({ "entries": [], "total": 0 }));
    }
    let mut reader = BufReader::new(file);
    let mut raw = Vec::new();
    let mut ring: VecDeque<Value> = VecDeque::with_capacity(limit);
    let mut total: usize = 0;
    while let Ok(true) = read_bounded_line(&mut reader, &mut raw) {
        let Ok(line) = std::str::from_utf8(&raw) else {
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(needle) = grep
            && !trimmed.contains(needle)
        {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(since) = since_ms
            && entry["ts_ms"].as_i64().is_some_and(|ts| ts < since)
        {
            continue;
        }
        if let Some(until) = until_ms
            && entry["ts_ms"].as_i64().is_some_and(|ts| ts > until)
        {
            continue;
        }
        if let Some(lvl) = &level_filter
            && entry["level"]
                .as_str()
                .is_none_or(|s| !s.eq_ignore_ascii_case(lvl))
        {
            continue;
        }
        if let Some(src) = source_filter
            && entry["source"].as_str() != Some(src)
        {
            continue;
        }
        if let Some(ev) = event_filter
            && entry["event"].as_str() != Some(ev)
        {
            continue;
        }
        total += 1;
        ensure!(total <= MAX_LOG_SCAN_ENTRIES, "log file too large");
        if ring.len() == limit {
            ring.pop_front();
        }
        ring.push_back(entry);
    }
    let entries: Vec<Value> = ring.into_iter().collect();
    Ok(json!({ "entries": entries, "total": total }))
}

impl Runtime {
    pub(crate) async fn read_health(&self) -> Result<Value> {
        let started_at_ms = self.health.lock().expect("health").started_at_ms();
        let now = now_ms();
        let uptime_ms = now.saturating_sub(started_at_ms);
        let active_tickets = self.active_tickets.lock().expect("active_tickets").len();
        let rss_bytes = crate::memory_guard::current_rss_bytes();
        let rss_mib = rss_bytes.map(|b| b / (1024 * 1024));
        Ok(json!({
            "ok": true,
            "version": env!("CARGO_PKG_VERSION"),
            "started_at_ms": started_at_ms,
            "uptime_ms": uptime_ms,
            "gateway_attached": self.gateway_client.is_connected(),
            "active_tickets": active_tickets,
            "rss_bytes": rss_bytes,
            "rss_mib": rss_mib,
            "memory_limit_mib": crate::memory_guard::configured_limit_mib(),
            "watchdog": {
                "memory_limit_mib": crate::memory_guard::configured_limit_mib(),
                "stall_timeout_secs": crate::memory_guard::configured_stall_timeout_secs(),
                "observed_panics": crate::memory_guard::observed_panic_count(),
            },
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::read_logs;
    use serde_json::json;
    use std::io::Write as _;

    #[test]
    fn read_logs_keeps_only_last_limit_entries_and_reports_total() {
        let dir = std::env::temp_dir().join(format!("vf-health-logs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut file = std::fs::File::create(dir.join("node.log")).unwrap();
        for i in 0..25 {
            writeln!(
                file,
                r#"{{"ts_ms":{},"level":"info","source":"node","event":"test.evt","seq":{}}}"#,
                1000 + i,
                i
            )
            .unwrap();
        }
        drop(file);

        let res = read_logs(&dir, &json!({ "limit": 5, "event": "test.evt" })).unwrap();
        assert_eq!(res["total"].as_u64(), Some(25));
        let entries = res["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0]["seq"].as_u64(), Some(20));
        assert_eq!(entries[4]["seq"].as_u64(), Some(24));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
