//! Minimal operational log reader and node health snapshot.
use super::Runtime;
use crate::clock::now_ms;
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    io::{BufRead as _, BufReader},
    path::Path,
};
use vibeface_bridge::platform::privatefs;

pub(crate) const MAX_LOG_READ: usize = 500;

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
    let reader = BufReader::new(file);
    let mut matched = Vec::new();
    for line in reader.lines() {
        let Ok(line) = line else {
            continue;
        };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(needle) = grep
            && !line.contains(needle)
        {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(&line) else {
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
        matched.push(entry);
    }
    ensure!(matched.len() <= 2_000_000, "log file too large");
    let total = matched.len();
    let start = total.saturating_sub(limit);
    let entries: Vec<Value> = matched.into_iter().skip(start).collect();
    Ok(json!({ "entries": entries, "total": total }))
}

impl Runtime {
    pub(crate) async fn read_health(&self) -> Result<Value> {
        let started_at_ms = self.health.lock().expect("health").started_at_ms();
        let now = now_ms();
        let uptime_ms = now.saturating_sub(started_at_ms);
        let active_tickets = self.active_tickets.lock().expect("active_tickets").len();
        Ok(json!({
            "ok": true,
            "version": env!("CARGO_PKG_VERSION"),
            "started_at_ms": started_at_ms,
            "uptime_ms": uptime_ms,
            "gateway_attached": self.gateway_client.is_connected(),
            "active_tickets": active_tickets,
        }))
    }
}
