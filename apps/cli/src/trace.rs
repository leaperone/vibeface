use anyhow::{Result, bail, ensure};
use clap::Args;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf};

use crate::logs::{LogValue, each_record, since_ms};
use crate::{data_dir, default_data_dir, now_ms};

/// A turn that logged nothing for this long since it started is listed as unfinished.
const UNFINISHED_AFTER_MS: i64 = 60_000;
const DEFAULT_SINCE_MS: i64 = 24 * 60 * 60 * 1000;
const SLOWEST: usize = 5;

#[derive(Args)]
pub(super) struct Trace {
    /// Turn trigger or message ID; omit it to summarize where turns spend their time.
    target: Option<String>,
    /// Earliest timestamp or relative age, such as 10m; defaults to 24h.
    #[arg(long)]
    since: Option<String>,
    /// Print one JSON object.
    #[arg(long)]
    json: bool,
    /// Node data directory.
    #[arg(long, env = "VIBEFACE_DATA_DIR", value_parser = data_dir, default_value_os_t = default_data_dir())]
    data_dir: PathBuf,
}

pub(super) async fn trace(options: Trace) -> Result<()> {
    ensure!(
        options.data_dir.join("node.log").exists(),
        "no Node log in {}; start the Node with this --data-dir first",
        options.data_dir.display()
    );
    let now = now_ms();
    let since = match (options.since.as_deref(), &options.target) {
        (Some(text), _) => since_ms(text)?,
        (None, Some(_)) => i64::MIN,
        (None, None) => now - DEFAULT_SINCE_MS,
    };
    let mut records = Vec::new();
    each_record(&options.data_dir, |record| {
        if record.ts_ms >= since && record.trigger.is_some() {
            records.push(record);
        }
    })?;
    records.sort_by_key(|record| record.ts_ms);
    match options.target {
        Some(target) => {
            let turn = turn_records(&records, &target);
            if turn.is_empty() {
                bail!("no log records for {target}");
            }
            let summary = turn_summary(&turn, now);
            if options.json {
                println!("{}", json!({"records":turn,"summary":summary}));
            } else {
                print_turn(&turn, &summary);
            }
        }
        None => {
            let summary = bottlenecks(&records, now);
            if options.json {
                println!("{summary}");
            } else {
                print_bottlenecks(&summary);
            }
        }
    }
    Ok(())
}

fn turn_records<'a>(records: &'a [LogValue], target: &str) -> Vec<&'a LogValue> {
    let of = |trigger: &str| -> Vec<&LogValue> {
        records
            .iter()
            .filter(|record| record.trigger.as_deref() == Some(trigger))
            .collect()
    };
    let exact = of(target);
    if exact.is_empty() {
        of(&format!("message:{target}"))
    } else {
        exact
    }
}

/// Bridge stage timings are fractional milliseconds; turn timings are whole.
fn number(record: &LogValue, key: &str) -> Option<i64> {
    record
        .fields
        .get(key)?
        .as_f64()
        .map(|value| value.round() as i64)
}

fn text<'a>(record: &'a LogValue, key: &str) -> &'a str {
    record.fields.get(key).and_then(Value::as_str).unwrap_or("")
}

fn slowest_stage(turn: &[&LogValue]) -> Value {
    turn.iter()
        .filter(|record| record.event == "provider.stage.finished")
        .filter_map(|record| Some((number(record, "elapsed_ms")?, record)))
        .max_by_key(|(elapsed, _)| *elapsed)
        .map_or(Value::Null, |(elapsed, record)| {
            json!({"provider":text(record, "provider"),"stage":text(record, "stage"),"elapsed_ms":elapsed})
        })
}

fn last_event<'a>(turn: &[&'a LogValue], events: &[&str]) -> Option<&'a LogValue> {
    turn.iter()
        .rev()
        .find(|record| events.contains(&record.event.as_str()))
        .copied()
}

/// The latest attempt: records from the last `agent.turn.started` on, or none.
fn latest_attempt<'a, 'b>(turn: &'b [&'a LogValue]) -> Option<&'b [&'a LogValue]> {
    let start = turn
        .iter()
        .rposition(|record| record.event == "agent.turn.started")?;
    Some(&turn[start..])
}

/// One trigger's latest attempt. `status` is `finished`, `held`, `running` or `not_started`.
fn turn_summary(turn: &[&LogValue], now: i64) -> Value {
    let last = turn.last().expect("a turn has records");
    let mut summary = json!({
        "trigger": last.trigger,
        "conversation_id": turn.iter().find_map(|record| record.conversation_id.clone()),
        "last_event": last.event,
        "age_ms": (now - last.ts_ms).max(0),
    });
    let Some(attempt) = latest_attempt(turn) else {
        summary["status"] = json!("not_started");
        return summary;
    };
    summary["queued_ms"] = json!(number(attempt[0], "queued_ms"));
    summary["first_output_ms"] = json!(
        last_event(attempt, &["agent.turn.first_output"])
            .and_then(|record| number(record, "elapsed_ms"))
    );
    summary["slowest_stage"] = slowest_stage(attempt);
    match last_event(attempt, &["agent.turn.finished", "agent.turn.held"]) {
        None => summary["status"] = json!("running"),
        Some(ended) => {
            let held = ended.event == "agent.turn.held";
            summary["status"] = json!(if held { "held" } else { "finished" });
            summary["state"] = if held {
                json!("held")
            } else {
                ended.fields.get("state").cloned().unwrap_or(json!("error"))
            };
            summary["duration_ms"] = json!(number(ended, "duration_ms"));
            summary["total_ms"] = json!(number(ended, "total_ms"));
        }
    }
    summary
}

/// Nearest-rank percentile of sorted values.
fn percentile(sorted: &[i64], percent: usize) -> Option<i64> {
    let rank = (sorted.len() * percent).div_ceil(100).max(1);
    sorted.get(rank - 1).copied()
}

fn stats(mut values: Vec<i64>) -> Value {
    values.sort_unstable();
    json!({"count":values.len(),"p50":percentile(&values, 50),"p90":percentile(&values, 90),"max":values.last()})
}

fn bottlenecks(records: &[LogValue], now: i64) -> Value {
    let mut turns: BTreeMap<&str, Vec<&LogValue>> = BTreeMap::new();
    for record in records {
        if let Some(trigger) = &record.trigger {
            turns.entry(trigger).or_default().push(record);
        }
    }
    let mut stages: BTreeMap<(&str, &str), Vec<i64>> = BTreeMap::new();
    for record in records
        .iter()
        .filter(|record| record.event == "provider.stage.finished")
    {
        if let Some(elapsed) = number(record, "elapsed_ms") {
            stages
                .entry((text(record, "provider"), text(record, "stage")))
                .or_default()
                .push(elapsed);
        }
    }
    let mut stages: Vec<Value> = stages
        .into_iter()
        .map(|((provider, stage), values)| {
            let mut row = stats(values);
            row["provider"] = json!(provider);
            row["stage"] = json!(stage);
            row
        })
        .collect();
    stages.sort_by_key(|row| std::cmp::Reverse(row["p90"].as_i64()));
    let summaries: Vec<Value> = turns.values().map(|turn| turn_summary(turn, now)).collect();
    let finished: Vec<&Value> = summaries
        .iter()
        .filter(|summary| summary["status"] == "finished")
        .collect();
    let values = |key: &str| -> Vec<i64> {
        finished
            .iter()
            .filter_map(|summary| summary[key].as_i64())
            .collect()
    };
    let turn_stats = json!({
        "queued_ms": stats(values("queued_ms")),
        "first_output_ms": stats(values("first_output_ms")),
        "duration_ms": stats(values("duration_ms")),
        "total_ms": stats(values("total_ms")),
    });
    let mut slowest: Vec<&Value> = finished
        .iter()
        .copied()
        .filter(|summary| summary["total_ms"].is_i64())
        .collect();
    slowest.sort_by_key(|summary| std::cmp::Reverse(summary["total_ms"].as_i64()));
    slowest.truncate(SLOWEST);
    let unfinished: Vec<&Value> = summaries
        .iter()
        .filter(|summary| {
            summary["status"] == "running"
                && summary["age_ms"]
                    .as_i64()
                    .is_some_and(|age| age >= UNFINISHED_AFTER_MS)
        })
        .collect();
    json!({
        "turns": turn_stats,
        "stages": stages,
        "slowest": slowest,
        "unfinished": unfinished,
    })
}

fn ms(value: &Value) -> String {
    value
        .as_i64()
        .map_or_else(|| "-".into(), |ms| format!("{ms}ms"))
}

fn stage_text(stage: &Value) -> String {
    if stage.is_null() {
        return "-".into();
    }
    format!(
        "{} {} {}",
        stage["provider"].as_str().unwrap_or(""),
        stage["stage"].as_str().unwrap_or(""),
        ms(&stage["elapsed_ms"])
    )
}

fn print_turn(turn: &[&LogValue], summary: &Value) {
    let first = turn[0].ts_ms;
    let mut previous = first;
    for record in turn {
        let fields = if record.fields.is_empty() {
            String::new()
        } else {
            Value::Object(record.fields.clone()).to_string()
        };
        println!(
            "+{}ms  (+{}ms)  {:<5} {} {fields}",
            record.ts_ms - first,
            record.ts_ms - previous,
            format!("{:?}", record.level).to_uppercase(),
            record.event,
        );
        previous = record.ts_ms;
    }
    let age = summary["age_ms"].as_i64().unwrap_or(0) / 1000;
    let last = summary["last_event"].as_str().unwrap_or("-");
    match summary["status"].as_str() {
        Some("finished" | "held") => {
            let mut line = format!("finished {}", summary["state"].as_str().unwrap_or("-"));
            for (name, key) in [
                ("queued", "queued_ms"),
                ("run", "duration_ms"),
                ("total", "total_ms"),
                ("first_output", "first_output_ms"),
            ] {
                if summary[key].is_i64() {
                    line.push_str(&format!(" {name}={}", ms(&summary[key])));
                }
            }
            println!("{line}");
        }
        Some("running") => println!("not finished: last event {last} {age}s ago"),
        _ => println!("no turn started: last event {last} {age}s ago"),
    }
    if !summary["slowest_stage"].is_null() {
        println!("slowest stage: {}", stage_text(&summary["slowest_stage"]));
    }
}

fn print_bottlenecks(summary: &Value) {
    println!(
        "{:<16} {:>6} {:>10} {:>10} {:>10}",
        "turns", "count", "p50", "p90", "max"
    );
    for key in ["queued_ms", "first_output_ms", "duration_ms", "total_ms"] {
        let row = &summary["turns"][key];
        println!(
            "{key:<16} {:>6} {:>10} {:>10} {:>10}",
            row["count"].as_u64().unwrap_or(0),
            ms(&row["p50"]),
            ms(&row["p90"]),
            ms(&row["max"])
        );
    }
    println!();
    println!(
        "{:<28} {:>6} {:>10} {:>10} {:>10}",
        "provider stage", "count", "p50", "p90", "max"
    );
    for row in summary["stages"].as_array().into_iter().flatten() {
        let name = format!(
            "{} {}",
            row["provider"].as_str().unwrap_or(""),
            row["stage"].as_str().unwrap_or("")
        );
        println!(
            "{name:<28} {:>6} {:>10} {:>10} {:>10}",
            row["count"].as_u64().unwrap_or(0),
            ms(&row["p50"]),
            ms(&row["p90"]),
            ms(&row["max"])
        );
    }
    println!();
    println!("slowest turns");
    for turn in summary["slowest"].as_array().into_iter().flatten() {
        println!(
            "  {} conversation={} total={} slowest stage: {}",
            turn["trigger"].as_str().unwrap_or("-"),
            turn["conversation_id"].as_str().unwrap_or("-"),
            ms(&turn["total_ms"]),
            stage_text(&turn["slowest_stage"])
        );
    }
    println!("unfinished turns");
    for turn in summary["unfinished"].as_array().into_iter().flatten() {
        println!(
            "  {} last event {} {}s ago",
            turn["trigger"].as_str().unwrap_or("-"),
            turn["last_event"].as_str().unwrap_or("-"),
            turn["age_ms"].as_i64().unwrap_or(0) / 1000
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(ts_ms: i64, trigger: &str, event: &str, fields: Value) -> LogValue {
        serde_json::from_value(json!({
            "ts_ms": ts_ms, "level": "info", "source": "node", "event": event, "message": "",
            "trigger": trigger, "fields": fields,
        }))
        .unwrap()
    }

    #[test]
    fn percentile_is_nearest_rank() {
        assert_eq!(percentile(&[1, 2, 3], 50), Some(2));
        assert_eq!(percentile(&[1, 2, 3], 90), Some(3));
        assert_eq!(percentile(&[7], 50), Some(7));
        assert_eq!(percentile(&[], 50), None);
    }

    #[test]
    fn message_ids_resolve_to_their_trigger() {
        let records = [record(1, "message:m1", "agent.turn.started", json!({}))];
        assert_eq!(turn_records(&records, "m1").len(), 1);
        assert_eq!(turn_records(&records, "message:m1").len(), 1);
        assert!(turn_records(&records, "m2").is_empty());
    }

    #[test]
    fn summary_ranks_stages_and_lists_stuck_turns() {
        let records = [
            record(
                0,
                "message:a",
                "agent.turn.started",
                json!({"queued_ms": 5}),
            ),
            record(
                10,
                "message:a",
                "provider.stage.finished",
                json!({"provider":"codex","stage":"Launch","elapsed_ms": 900.4}),
            ),
            record(
                20,
                "message:a",
                "provider.stage.finished",
                json!({"provider":"codex","stage":"Run","elapsed_ms": 40.0}),
            ),
            record(
                30,
                "message:a",
                "agent.turn.finished",
                json!({"state":"succeeded","duration_ms": 30, "total_ms": 35}),
            ),
            record(
                100,
                "message:b",
                "agent.turn.started",
                json!({"queued_ms": 1}),
            ),
            record(
                200,
                "message:b",
                "provider.stage.finished",
                json!({"provider":"codex","stage":"Launch","elapsed_ms": 100.0}),
            ),
        ];
        let summary = bottlenecks(&records, 200 + UNFINISHED_AFTER_MS);
        assert_eq!(summary["turns"]["queued_ms"]["count"], 1);
        assert_eq!(summary["turns"]["total_ms"]["max"], 35);
        assert_eq!(summary["stages"][0]["stage"], "Launch");
        assert_eq!(summary["stages"][0]["max"], 900);
        assert_eq!(summary["slowest"][0]["trigger"], "message:a");
        assert_eq!(summary["slowest"][0]["slowest_stage"]["stage"], "Launch");
        assert_eq!(summary["unfinished"].as_array().unwrap().len(), 1);
        assert_eq!(summary["unfinished"][0]["trigger"], "message:b");
        assert_eq!(
            summary["unfinished"][0]["last_event"],
            "provider.stage.finished"
        );
        assert!(
            bottlenecks(&records, 201)["unfinished"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn held_turn_is_excluded_from_slowest_and_turn_stats() {
        let records = [
            record(
                0,
                "message:held",
                "agent.turn.started",
                json!({"queued_ms": 500}),
            ),
            record(
                200,
                "message:held",
                "agent.turn.held",
                json!({"duration_ms": 200, "total_ms": 700}),
            ),
            record(
                300,
                "message:done",
                "agent.turn.started",
                json!({"queued_ms": 5}),
            ),
            record(
                310,
                "message:done",
                "agent.turn.first_output",
                json!({"elapsed_ms": 10}),
            ),
            record(
                330,
                "message:done",
                "agent.turn.finished",
                json!({"state": "succeeded", "duration_ms": 30, "total_ms": 35}),
            ),
        ];
        let held: Vec<&LogValue> = turn_records(&records, "message:held");
        assert_eq!(turn_summary(&held, 1000)["status"], "held");
        let summary = bottlenecks(&records, 1000 + UNFINISHED_AFTER_MS);
        assert_eq!(summary["slowest"].as_array().unwrap().len(), 1);
        assert_eq!(summary["slowest"][0]["trigger"], "message:done");
        assert_eq!(summary["turns"]["queued_ms"]["count"], 1);
        assert_eq!(summary["turns"]["queued_ms"]["max"], 5);
        assert_eq!(summary["turns"]["first_output_ms"]["count"], 1);
        assert_eq!(summary["turns"]["first_output_ms"]["max"], 10);
        assert_eq!(summary["turns"]["duration_ms"]["count"], 1);
        assert_eq!(summary["turns"]["duration_ms"]["max"], 30);
        assert_eq!(summary["turns"]["total_ms"]["count"], 1);
        assert_eq!(summary["turns"]["total_ms"]["max"], 35);
        assert!(summary["unfinished"].as_array().unwrap().is_empty());
    }

    #[test]
    fn steer_refused_only_is_not_started_and_never_unfinished() {
        let records = [
            record(0, "message:steer", "input.accepted", json!({})),
            record(10, "message:steer", "agent.turn.steer_refused", json!({})),
        ];
        let turn: Vec<&LogValue> = records.iter().collect();
        let now = 10 + UNFINISHED_AFTER_MS * 10;
        assert_eq!(turn_summary(&turn, now)["status"], "not_started");
        let summary = bottlenecks(&records, now);
        assert!(summary["unfinished"].as_array().unwrap().is_empty());
    }

    #[test]
    fn second_attempt_without_first_output_has_null_first_output_ms() {
        let records = [
            record(
                0,
                "message:retry",
                "agent.turn.started",
                json!({"attempt": 1, "queued_ms": 10}),
            ),
            record(
                20,
                "message:retry",
                "agent.turn.first_output",
                json!({"elapsed_ms": 20}),
            ),
            record(
                50,
                "message:retry",
                "agent.turn.finished",
                json!({"state": "failed", "duration_ms": 50, "total_ms": 60}),
            ),
            record(
                100,
                "message:retry",
                "agent.turn.started",
                json!({"attempt": 2, "queued_ms": 110}),
            ),
            record(
                140,
                "message:retry",
                "agent.turn.finished",
                json!({"state": "failed", "duration_ms": 40, "total_ms": 150}),
            ),
        ];
        let turn: Vec<&LogValue> = records.iter().collect();
        assert!(turn_summary(&turn[..4], 120)["first_output_ms"].is_null());
        let summary = turn_summary(&turn, 200);
        assert_eq!(summary["status"], "finished");
        assert_eq!(summary["queued_ms"], 110);
        assert_eq!(summary["duration_ms"], 40);
        assert_eq!(summary["total_ms"], 150);
        assert!(summary["first_output_ms"].is_null());
    }
}
