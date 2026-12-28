//! Lightweight schema validation for the signed Bot and ticket database.
use anyhow::{Result, bail, ensure};
use rusqlite::Connection;
use std::collections::BTreeSet;

#[allow(dead_code)]
const DERIVED_TABLES: &[&str] = &["tickets"];

#[allow(dead_code)]
const DERIVED_INDEXES: &[(&str, &str)] = &[
    ("tickets", "tickets_state_updated"),
    ("tickets", "tickets_target_updated"),
];

const EXPECTED_TABLES: &[&str] = &[
    "addresses",
    "bot_profiles",
    "bot_proposals",
    "bot_receipts",
    "bot_turns",
    "identity_meta",
    "invites",
    "networks",
    "ticket_heads",
    "ticket_log",
    "ticket_runs",
    "tickets",
];

pub(crate) fn validate_application_schema(connection: &Connection) -> Result<()> {
    let mut stmt = connection.prepare(
        "SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    )?;
    let names: BTreeSet<String> = stmt
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let expected: BTreeSet<String> = EXPECTED_TABLES.iter().map(|s| (*s).to_owned()).collect();
    ensure!(
        names == expected,
        "unexpected database tables; expected {expected:?}, got {names:?}"
    );
    let integrity: String = connection.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    if integrity != "ok" {
        bail!("database integrity check failed: {integrity}");
    }
    Ok(())
}
