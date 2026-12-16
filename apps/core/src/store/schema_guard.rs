use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension as _};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ColumnShape {
    type_name: String,
    notnull: bool,
    default_value: Option<String>,
    pk: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct IndexShape {
    unique: bool,
    origin: String,
    partial: bool,
    columns: Vec<IndexColumn>,
    definition: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct IndexColumn {
    kind: i64,
    name: Option<String>,
    descending: bool,
    collation: String,
    key: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ForeignKeyColumn {
    sequence: u32,
    table: String,
    from: String,
    to: Option<String>,
    on_update: String,
    on_delete: String,
    matching: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TableShape {
    columns: BTreeMap<String, ColumnShape>,
    indexes: BTreeMap<String, IndexShape>,
    foreign_keys: Vec<Vec<ForeignKeyColumn>>,
    checks: Vec<Vec<String>>,
    deferred_foreign_keys: bool,
}
type ApplicationShape = BTreeMap<String, TableShape>;

static EXPECTED_SHAPE: OnceLock<ApplicationShape> = OnceLock::new();

// These objects contain only derived query data. Missing objects may be rebuilt after
// validating every other application constraint; conflicting definitions are refused.
const DERIVED_TABLES: &[&str] = &[
    "conversation_setting_writes",
    "memory_history_operations",
    "memory_winner_chain",
    "conversation_history_revisions",
    "workspace_tasks_lookup",
    "workspace_assignments_lookup",
    "session_digests",
    "work_journal",
];
const DERIVED_INDEXES: &[(&str, &str)] = &[
    ("events", "events_forks_ordered"),
    ("events", "events_input_identity"),
    ("work_runs", "work_runs_reconcile"),
    ("messages", "messages_history"),
    ("messages", "messages_replies_status"),
    ("messages", "messages_bot_sender"),
    ("works", "works_history"),
    ("works", "works_inbox"),
    ("works", "works_ended"),
    ("bot_changes", "bot_changes_history"),
    ("questions", "questions_history"),
    ("session_owners", "session_owners_history"),
    ("scheduler_jobs", "scheduler_jobs_history"),
    ("scheduler_jobs", "scheduler_jobs_main_history"),
    ("scheduler_jobs", "scheduler_jobs_hold"),
    ("scheduler_jobs", "scheduler_jobs_context"),
    ("pending_checks", "pending_checks_history"),
    ("pending_checks", "pending_checks_scope"),
    ("scheduler_sessions", "scheduler_sessions_active"),
    ("work_stops", "work_stops_conversation"),
    ("work_dispatches", "work_dispatches_conversation"),
    ("work_dispatches", "work_dispatches_unresolved"),
    (
        "conversation_setting_writes",
        "conversation_setting_observed",
    ),
    ("memory_winner_chain", "memory_winner_depth"),
    ("memory_history_operations", "memory_history_conflicts"),
    ("schedules", "schedules_history"),
    ("memories", "memories_history"),
    ("skills", "skills_history"),
    ("workspace_assignments_lookup", "workspace_assignments_work"),
    ("session_digests", "session_digests_conversation"),
    ("session_digests", "session_digests_updated"),
    ("work_journal", "work_journal_conversation"),
];

// The new covering indexes or existing primary keys already serve these prefixes.
// Only remove the exact former definitions; preserve any user-modified index.
const SUPERSEDED_INDEXES: &[(&str, &str)] = &[
    (
        "messages_order",
        "CREATE INDEX messages_order ON messages(network_id,conversation_id,rank)",
    ),
    (
        "memories_conversation",
        "CREATE INDEX memories_conversation ON memories(network_id,conversation_id)",
    ),
    (
        "bot_changes_order",
        "CREATE INDEX bot_changes_order ON bot_changes(network_id,conversation_id,rank)",
    ),
    (
        "questions_conversation",
        "CREATE INDEX questions_conversation ON questions(network_id,conversation_id,rank)",
    ),
];

fn normalize_type_name(raw: &str) -> String {
    raw.trim().to_ascii_uppercase()
}

fn normalize_default(raw: Option<String>) -> Option<String> {
    raw.map(|value| value.trim().to_string())
}

// Tokenize metadata SQL so formatting and identifier quoting do not change the signature.
// String literals retain their exact bytes because they affect CHECK and partial predicates.
fn sql_tokens(sql: &str) -> Vec<String> {
    let chars: Vec<_> = sql.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() || c == ';' {
            i += 1;
            continue;
        }
        if c == '-' && chars.get(i + 1) == Some(&'-') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }
        if matches!(c, '\'' | '"' | '`' | '[') {
            let end = if c == '[' { ']' } else { c };
            let mut value = String::new();
            i += 1;
            while i < chars.len() {
                if chars[i] == end {
                    i += 1;
                    if c != '[' && chars.get(i) == Some(&end) {
                        value.push(end);
                        i += 1;
                        continue;
                    }
                    break;
                }
                value.push(chars[i]);
                i += 1;
            }
            tokens.push(if c == '\'' {
                format!("'{}'", value.replace('\'', "''"))
            } else {
                value.to_ascii_lowercase()
            });
        } else if c.is_alphanumeric() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            tokens.push(
                chars[start..i]
                    .iter()
                    .collect::<String>()
                    .to_ascii_lowercase(),
            );
        } else {
            tokens.push(c.to_string());
            i += 1;
        }
    }
    tokens
}

fn application_shape(connection: &Connection) -> Result<ApplicationShape> {
    let mut tables = BTreeSet::new();
    let mut stmt = connection.prepare(
        "SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    )?;
    let names = stmt.query_map([], |row| row.get::<_, String>(0))?;
    for name in names {
        tables.insert(name?);
    }

    let mut shape = ApplicationShape::new();
    for table in tables {
        let mut columns = BTreeMap::new();
        let pragma = format!("PRAGMA table_info(\"{}\")", table.replace('"', "\"\""));
        let mut stmt = connection.prepare(&pragma)?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, u32>(5)?,
            ))
        })?;
        for row in rows {
            let (name, type_name, notnull, default_value, pk) = row?;
            columns.insert(
                name,
                ColumnShape {
                    type_name: normalize_type_name(&type_name),
                    notnull: notnull != 0,
                    default_value: normalize_default(default_value),
                    pk,
                },
            );
        }
        let sql: String = connection.query_row(
            "SELECT sql FROM sqlite_schema WHERE type='table' AND name=?1",
            [&table],
            |row| row.get(0),
        )?;
        let tokens = sql_tokens(&sql);
        let mut checks = Vec::new();
        for (offset, token) in tokens.iter().enumerate() {
            if token != "check" || tokens.get(offset + 1).map(String::as_str) != Some("(") {
                continue;
            }
            let mut depth = 0;
            let mut expression = Vec::new();
            for token in &tokens[offset + 1..] {
                if token == "(" {
                    depth += 1;
                }
                if token == ")" {
                    depth -= 1;
                }
                expression.push(token.clone());
                if depth == 0 {
                    break;
                }
            }
            checks.push(expression);
        }
        checks.sort();
        let mut foreign_keys = BTreeMap::<i64, Vec<ForeignKeyColumn>>::new();
        let mut stmt = connection.prepare(
            "SELECT id, seq, \"table\", \"from\", \"to\", on_update, on_delete, \"match\"
             FROM pragma_foreign_key_list(?1) ORDER BY id, seq",
        )?;
        let rows = stmt.query_map([&table], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                ForeignKeyColumn {
                    sequence: row.get(1)?,
                    table: row.get(2)?,
                    from: row.get(3)?,
                    to: row.get(4)?,
                    on_update: row.get(5)?,
                    on_delete: row.get(6)?,
                    matching: row.get(7)?,
                },
            ))
        })?;
        for row in rows {
            let (id, column) = row?;
            foreign_keys.entry(id).or_default().push(column);
        }
        let mut foreign_keys: Vec<_> = foreign_keys.into_values().collect();
        foreign_keys.sort();
        let mut indexes = BTreeMap::new();
        let mut stmt = connection
            .prepare("SELECT name, \"unique\", origin, partial FROM pragma_index_list(?1)")?;
        let rows = stmt.query_map([&table], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, bool>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, bool>(3)?,
            ))
        })?;
        for row in rows {
            let (name, unique, origin, partial) = row?;
            let mut detail = connection.prepare(
                "SELECT CASE WHEN cid >= 0 THEN 0 ELSE cid END, name, desc, coll, key
                 FROM pragma_index_xinfo(?1) ORDER BY seqno",
            )?;
            let columns = detail
                .query_map([&name], |row| {
                    Ok(IndexColumn {
                        kind: row.get(0)?,
                        name: row.get(1)?,
                        descending: row.get(2)?,
                        collation: row.get(3)?,
                        key: row.get(4)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let sql: Option<String> = connection.query_row(
                "SELECT sql FROM sqlite_schema WHERE type='index' AND name=?1",
                [&name],
                |row| row.get(0),
            )?;
            let definition = sql.map(|sql| {
                let tokens = sql_tokens(&sql);
                // The index name is not part of its expressions or partial predicate.
                tokens
                    .iter()
                    .position(|token| token == "on")
                    .map(|offset| tokens[offset + 1..].to_vec())
                    .unwrap_or(tokens)
            });
            indexes.insert(
                name,
                IndexShape {
                    unique,
                    origin,
                    partial,
                    columns,
                    definition,
                },
            );
        }
        shape.insert(
            table,
            TableShape {
                columns,
                indexes,
                foreign_keys,
                checks,
                deferred_foreign_keys: tokens.iter().any(|token| token == "deferrable"),
            },
        );
    }
    Ok(shape)
}

fn expected_application_shape() -> Result<&'static ApplicationShape> {
    if let Some(shape) = EXPECTED_SHAPE.get() {
        return Ok(shape);
    }
    let connection = Connection::open_in_memory().context("build expected schema")?;
    connection
        .execute_batch(super::INITIAL_SCHEMA)
        .context("apply authoritative initial schema")?;
    let shape = application_shape(&connection)?;
    let _ = EXPECTED_SHAPE.set(shape);
    Ok(EXPECTED_SHAPE.get().expect("expected schema cache"))
}

/// Checks required columns, indexes and constraints before the runtime can write.
/// Extra user tables and indexes are ignored. Column order is ignored.
pub(crate) fn validate_application_schema(connection: &Connection) -> Result<()> {
    validate_schema(connection, false)
}

pub(crate) fn validate_readonly_schema(connection: &Connection) -> Result<()> {
    validate_schema(connection, true)
}

pub(crate) fn install_derived_objects(connection: &Connection) -> Result<()> {
    validate_schema(connection, true)?;
    let mut superseded = Vec::new();
    for &(name, expected) in SUPERSEDED_INDEXES {
        let sql: Option<String> = connection
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE type='index' AND name=?",
                [name],
                |row| row.get(0),
            )
            .optional()?;
        if sql.is_some_and(|sql| sql_tokens(&sql) == sql_tokens(expected)) {
            superseded.push(name);
        }
    }
    let present = |kind: &str, name: &str| -> Result<bool> {
        Ok(connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type=? AND name=?)",
            [kind, name],
            |row| row.get(0),
        )?)
    };
    let mut missing = Vec::new();
    for &table in DERIVED_TABLES {
        if !present("table", table)? {
            missing.push(("table", table));
        }
    }
    let rebuild_settings = missing.iter().any(|(_, name)| {
        matches!(
            *name,
            "conversation_setting_writes" | "memory_history_operations" | "memory_winner_chain"
        )
    });
    let rebuild_workspace = missing.iter().any(|(_, name)| {
        matches!(
            *name,
            "workspace_tasks_lookup" | "workspace_assignments_lookup"
        )
    });
    let rebuild_work_journal = missing.contains(&("table", "work_journal"));
    let initialize_history = missing.contains(&("table", "conversation_history_revisions"));
    for &(_, index) in DERIVED_INDEXES {
        if !present("index", index)? {
            missing.push(("index", index));
        }
    }
    if missing.is_empty() && superseded.is_empty() {
        return Ok(());
    }

    // Execute the authoritative definitions, rather than a second hand-maintained DDL.
    let reference = Connection::open_in_memory()?;
    reference.execute_batch(super::INITIAL_SCHEMA)?;
    let tx = connection.unchecked_transaction()?;
    for (kind, name) in missing {
        let sql: String = reference.query_row(
            "SELECT sql FROM sqlite_schema WHERE type=? AND name=?",
            [kind, name],
            |row| row.get(0),
        )?;
        tx.execute_batch(&sql)?;
    }
    for name in superseded {
        tx.execute_batch(&format!("DROP INDEX {name}"))?;
    }
    validate_application_schema(&tx)?;
    if rebuild_settings || rebuild_workspace || rebuild_work_journal || initialize_history {
        let mut statement = tx.prepare("SELECT network_id FROM networks ORDER BY network_id")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let network: String = row.get(0)?;
            if rebuild_settings {
                super::conversation_settings_projection::rebuild_projection(&tx, &network)?;
            }
            if rebuild_workspace {
                super::workspace::rebuild_lookup_projection(&tx, &network)?;
            }
            if rebuild_work_journal {
                super::work_journal::rebuild_projection(&tx, &network)?;
            }
            if initialize_history {
                // This is local cache metadata, not part of the signed shared state.
                // A new random starting epoch cannot reuse a prior zero cursor after repair.
                tx.execute(
                    "INSERT INTO conversation_history_revisions(network_id,conversation_id,revision) VALUES(?,'',(random() & 0x3fffffffffffffff)+1)",
                    [&network],
                )?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

fn validate_schema(connection: &Connection, allow_missing_derived: bool) -> Result<()> {
    let mismatches = schema_mismatches(connection, allow_missing_derived)?;
    if mismatches.is_empty() {
        return Ok(());
    }
    bail!(
        "data_schema_mismatch: database user_version matches the current data epoch but schema metadata does not match this Core build. \
Keep a backup of the Node data directory and its identity. This database needs offline repair before this Core can start; do not wipe identity or change the data epoch.\n{}",
        mismatches.join("\n")
    );
}

/// Sorted, human-readable list of every way `connection` differs from this Core's schema.
fn schema_mismatches(connection: &Connection, allow_missing_derived: bool) -> Result<Vec<String>> {
    let expected = expected_application_shape()?;
    let actual = application_shape(connection)?;
    let mut mismatches = Vec::new();

    for (table, expected_table) in expected {
        let Some(actual_table) = actual.get(table) else {
            if allow_missing_derived && DERIVED_TABLES.contains(&table.as_str()) {
                continue;
            }
            mismatches.push(format!("{table}: missing table"));
            continue;
        };
        for (index, expected_index) in &expected_table.indexes {
            if allow_missing_derived
                && DERIVED_INDEXES.contains(&(table.as_str(), index.as_str()))
                && !actual_table.indexes.contains_key(index)
            {
                continue;
            }
            if actual_table.indexes.get(index) != Some(expected_index) {
                mismatches.push(format!(
                    "{table}.{index}: required index metadata does not match this Core"
                ));
            }
        }
        if actual_table.foreign_keys != expected_table.foreign_keys
            || actual_table.deferred_foreign_keys != expected_table.deferred_foreign_keys
        {
            mismatches.push(format!(
                "{table}: foreign key constraints do not match this Core"
            ));
        }
        if actual_table.checks != expected_table.checks {
            mismatches.push(format!("{table}: CHECK constraints do not match this Core"));
        }
        for (column, expected_column) in &expected_table.columns {
            let Some(actual_column) = actual_table.columns.get(column) else {
                mismatches.push(format!("{table}.{column}: missing column"));
                continue;
            };
            if actual_column != expected_column {
                mismatches.push(format!(
                    "{table}.{column}: metadata does not match this Core"
                ));
            }
        }
    }

    mismatches.sort();
    Ok(mismatches)
}

// ---------------------------------------------------------------------------------------------
// One-time additive repair of databases created by an older build.
//
// `1_initial.sql` was edited in place between `core-v0.0.1-hourly.2026112117` and later builds
// while `DATA_EPOCH` stayed 1, so such databases are refused with `data_schema_mismatch`.
// Cunky approved (2026-12-07, direction 2) a repair that is strictly additive and nothing else:
//
// | object                               | added as                         | meaning of the value an old row gets |
// | ------------------------------------ | -------------------------------- | ------------------------------------ |
// | `messages.quotes`                    | `TEXT NULL`                      | NULL: the message quotes nothing     |
// | `scheduler_sessions.parked_at`       | `TEXT NULL`                      | NULL: no parked cursor to resume     |
// | `scheduler_jobs.accepted_at_ms`      | `INTEGER NOT NULL DEFAULT 0`     | 0: no acceptance time recorded; such a queued job sorts first, and the first slow launch dates it (`settle_failed_start`) so it gets the normal launch wait |
// | `scheduler_jobs.retry_at_ms`         | `INTEGER NOT NULL DEFAULT 0`     | 0: no retry wait                     |
// | `scheduler_jobs.start_failures`      | `INTEGER NOT NULL DEFAULT 0`     | 0: no start failure recorded         |
// | `scheduler_native_sessions` (table)  | created empty                    | empty: no saved parked native session |
//
// Derived objects (`session_digests`, `work_journal` and their indexes) are not handled here:
// `install_derived_objects` already rebuilds them from the signed events, so they stay a
// derived-object concern. Any other difference, including a whitelisted object that exists with
// a different shape, is not repaired and the database is still refused untouched.
// ---------------------------------------------------------------------------------------------

/// New nullable or defaulted columns the repair may add to an existing table.
const ADDITIVE_COLUMNS: &[(&str, &str)] = &[
    ("messages", "quotes"),
    ("scheduler_sessions", "parked_at"),
    ("scheduler_jobs", "accepted_at_ms"),
    ("scheduler_jobs", "retry_at_ms"),
    ("scheduler_jobs", "start_failures"),
];

/// New tables the repair may create empty, together with their indexes.
const ADDITIVE_TABLES: &[&str] = &["scheduler_native_sessions"];

/// DDL that adds exactly the whitelisted missing objects, or `None` when the database already
/// matches or differs in any other way (those are left to the normal refusal).
fn additive_repair_plan(connection: &Connection) -> Result<Option<Vec<String>>> {
    let mismatches = schema_mismatches(connection, true)?;
    if mismatches.is_empty() {
        return Ok(None);
    }
    let mut allowed: BTreeSet<String> = ADDITIVE_COLUMNS
        .iter()
        .map(|(table, column)| format!("{table}.{column}: missing column"))
        .collect();
    allowed.extend(
        ADDITIVE_TABLES
            .iter()
            .map(|table| format!("{table}: missing table")),
    );
    if mismatches
        .iter()
        .any(|mismatch| !allowed.contains(mismatch))
    {
        return Ok(None);
    }
    let expected = expected_application_shape()?;
    let reference = Connection::open_in_memory()?;
    reference.execute_batch(super::INITIAL_SCHEMA)?;
    let mut statements = Vec::new();
    for &(table, column) in ADDITIVE_COLUMNS {
        if !mismatches.contains(&format!("{table}.{column}: missing column")) {
            continue;
        }
        let shape = expected
            .get(table)
            .and_then(|table| table.columns.get(column))
            .with_context(|| format!("{table}.{column} is not in the current schema"))?;
        // SQLite cannot add a NOT NULL column without a default, or a primary key column.
        if shape.pk != 0 || (shape.notnull && shape.default_value.is_none()) {
            bail!("{table}.{column} cannot be added without rewriting existing rows");
        }
        let mut statement = format!(
            "ALTER TABLE \"{table}\" ADD COLUMN \"{column}\" {}",
            shape.type_name
        );
        if shape.notnull {
            statement.push_str(" NOT NULL");
        }
        if let Some(default) = &shape.default_value {
            statement.push_str(&format!(" DEFAULT {default}"));
        }
        statements.push(statement);
    }
    for &table in ADDITIVE_TABLES {
        if !mismatches.contains(&format!("{table}: missing table")) {
            continue;
        }
        let sql: String = reference.query_row(
            "SELECT sql FROM sqlite_schema WHERE type='table' AND name=?",
            [table],
            |row| row.get(0),
        )?;
        statements.push(sql);
        let mut indexes = reference.prepare(
            "SELECT sql FROM sqlite_schema WHERE type='index' AND tbl_name=? AND sql IS NOT NULL ORDER BY name",
        )?;
        for sql in indexes.query_map([table], |row| row.get::<_, String>(0))? {
            statements.push(sql?);
        }
    }
    Ok(Some(statements))
}

/// Takes a consistent copy of the database next to it with `VACUUM INTO` and checks it.
fn backup_before_repair(connection: &Connection, database: &Path) -> Result<PathBuf> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default();
    let mut name = database
        .file_name()
        .context("database path has no file name")?
        .to_owned();
    // The random suffix keeps two repairs within one millisecond from colliding, because
    // `VACUUM INTO` refuses to overwrite.
    name.push(format!(
        ".pre-schema-repair-{stamp}-{}.bak",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    let backup = database.with_file_name(name);
    let target = backup.to_str().context("backup path is not valid UTF-8")?;
    connection
        .execute("VACUUM INTO ?1", [target])
        .with_context(|| format!("back up the database to {}", backup.display()))?;
    let verified = (|| -> Result<()> {
        vibeface_bridge::platform::privatefs::restrict_file(&backup)?;
        let copy =
            Connection::open_with_flags(&backup, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let check: String = copy.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
        ensure!(check == "ok", "backup failed its integrity check: {check}");
        let original: u32 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let copied: u32 = copy.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        ensure!(original == copied, "backup has a different user_version");
        Ok(())
    })();
    if let Err(error) = verified {
        let _ = std::fs::remove_file(&backup);
        return Err(error.context("verify the pre-repair backup"));
    }
    Ok(backup)
}

/// Repairs a database from an older build when, and only when, every difference from this Core's
/// schema is one of the whitelisted additive objects (or a derived object).
///
/// Order: plan, consistent backup (path logged), then one `BEGIN IMMEDIATE` transaction that runs
/// all DDL and revalidates the schema before committing; any error rolls everything back. Returns
/// the backup path when it repaired something and `None` when there was nothing to do (which makes
/// repeated runs a no-op), so the caller can revalidate completely after installing derived
/// objects.
pub(crate) fn repair_additive_drift(
    connection: &mut Connection,
    database: &Path,
) -> Result<Option<PathBuf>> {
    repair_additive_drift_with(connection, database, &mut |_| Ok(()))
}

fn repair_additive_drift_with(
    connection: &mut Connection,
    database: &Path,
    after_statement: &mut dyn FnMut(usize) -> Result<()>,
) -> Result<Option<PathBuf>> {
    let Some(plan) = additive_repair_plan(connection)? else {
        return Ok(None);
    };
    tracing::warn!(
        event = "store.schema_repair.planned",
        statements = plan.len(),
        "database predates this schema; additive repair planned"
    );
    let backup = backup_before_repair(connection, database)?;
    tracing::info!(
        event = "store.schema_repair.backup",
        path = %backup.display(),
        "consistent pre-repair backup written"
    );
    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let applied = (|| -> Result<usize> {
        // Another process may have repaired it between the plan and the lock.
        let Some(plan) = additive_repair_plan(&tx)? else {
            return Ok(0);
        };
        for (index, statement) in plan.iter().enumerate() {
            tx.execute_batch(statement)
                .with_context(|| format!("run repair statement: {statement}"))?;
            after_statement(index + 1)?;
        }
        validate_schema(&tx, true).context("schema is still invalid after the repair")?;
        Ok(plan.len())
    })();
    match applied {
        Ok(0) => {
            tx.rollback()?;
            Ok(None)
        }
        Ok(count) => {
            tx.commit()?;
            tracing::info!(
                event = "store.schema_repair.committed",
                statements = count,
                backup = %backup.display(),
                "additive schema repair committed"
            );
            Ok(Some(backup))
        }
        Err(error) => {
            drop(tx);
            tracing::error!(
                event = "store.schema_repair.rolled_back",
                backup = %backup.display(),
                %error,
                "additive schema repair failed and was rolled back"
            );
            Err(error.context(format!(
                "additive schema repair rolled back; the database is unchanged and the pre-repair backup is {}",
                backup.display()
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{INITIAL_SCHEMA, SCHEMA_VERSION, Store};

    fn init_current_db(connection: &Connection) -> rusqlite::Result<()> {
        connection.execute_batch(INITIAL_SCHEMA)?;
        connection.pragma_update(None, "user_version", SCHEMA_VERSION)
    }

    #[test]
    fn missing_current_columns_are_refused_without_mutating_database_bytes() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("vibeface-schema-guard-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let path = dir.join("node.sqlite3");
        {
            let db = Connection::open(&path)?;
            init_current_db(&db)?;
            db.execute_batch(
                "ALTER TABLE messages RENAME COLUMN target TO missing_target;
                 ALTER TABLE scheduler_jobs RENAME COLUMN scope TO missing_scope;
                 ALTER TABLE events RENAME COLUMN causal_clock TO missing_clock;",
            )?;
            db.execute(
                "INSERT INTO identity_meta(key,value) VALUES('device','test-device')",
                [],
            )?;
        }
        let before = std::fs::read(&path)?;

        let open_result = Store::open(&path);
        assert!(open_result.is_err());
        let message = open_result.err().expect("open error").to_string();
        assert!(message.contains("data_schema_mismatch"));
        assert!(message.contains("messages.target"));
        assert!(message.contains("scheduler_jobs.scope"));
        assert!(message.contains("events.causal_clock"));
        assert_eq!(std::fs::read(&path)?, before);

        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    fn assert_schema_refused(schema: &str, expected_diagnostic: &str) -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "vibeface-schema-integrity-{}",
            uuid::Uuid::new_v4()
        ));
        crate::config::private_dir(&dir)?;
        let path = dir.join("node.sqlite3");
        {
            let db = Connection::open(&path)?;
            db.execute_batch(schema)?;
            db.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            db.execute(
                "INSERT INTO identity_meta(key,value) VALUES('device','preserved-device')",
                [],
            )?;
        }
        let before = std::fs::read(&path)?;
        let error = match Store::open(&path) {
            Ok(_) => panic!("incompatible schema was accepted"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("data_schema_mismatch"), "{error}");
        assert!(error.contains(expected_diagnostic), "{error}");
        assert!(
            error.contains("backup") && error.contains("offline repair"),
            "{error}"
        );
        assert_eq!(std::fs::read(&path)?, before);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn missing_or_changed_integrity_indexes_are_refused_without_writes() -> Result<()> {
        for statement in [
            "DROP INDEX events_main;",
            "DROP INDEX invites_invite_hash;",
            "DROP INDEX events_main; CREATE INDEX events_main ON events(network_id,author,seq) WHERE main=1;",
            "DROP INDEX events_main; CREATE UNIQUE INDEX events_main ON events(network_id,author,seq) WHERE main=0;",
            "DROP INDEX events_main; CREATE UNIQUE INDEX events_main ON events(network_id,author,seq);",
            "DROP INDEX events_main; CREATE UNIQUE INDEX events_main ON events(network_id,author,hash) WHERE main=1;",
            "DROP INDEX events_main; CREATE UNIQUE INDEX events_main ON events(network_id,author COLLATE NOCASE,seq) WHERE main=1;",
            "DROP INDEX triage_queue_claim; CREATE INDEX triage_queue_claim ON triage_queue(json_extract(event,'$.wrong'),json_extract(event,'$._triage.attempt'),json_extract(event,'$._triage.state'),ts_ms,event_id);",
        ] {
            let schema = format!("{INITIAL_SCHEMA}\n{statement}");
            let index = if statement.contains("invites_invite_hash") {
                "invites_invite_hash"
            } else if statement.contains("triage_queue_claim") {
                "triage_queue_claim"
            } else {
                "events_main"
            };
            assert_schema_refused(&schema, index)?;
        }
        Ok(())
    }

    #[test]
    fn foreign_key_and_check_changes_with_identical_columns_are_refused_without_writes()
    -> Result<()> {
        let foreign_key = ", CONSTRAINT `0` FOREIGN KEY (`network_id`) REFERENCES `networks` (`network_id`) ON UPDATE NO ACTION ON DELETE NO ACTION";
        assert!(INITIAL_SCHEMA.contains(foreign_key));
        assert_schema_refused(
            &INITIAL_SCHEMA.replace(foreign_key, ""),
            "events: foreign key",
        )?;
        assert_schema_refused(
            &INITIAL_SCHEMA.replace("ON DELETE NO ACTION", "ON DELETE CASCADE"),
            "events: foreign key",
        )?;
        assert_schema_refused(
            &INITIAL_SCHEMA.replace(
                "ON DELETE NO ACTION",
                "ON DELETE NO ACTION DEFERRABLE INITIALLY DEFERRED",
            ),
            "events: foreign key",
        )?;
        assert_schema_refused(
            &INITIAL_SCHEMA.replace(
                "`main` integer NOT NULL",
                "`main` integer NOT NULL CHECK(main IN (0,1))",
            ),
            "events: CHECK",
        )?;
        Ok(())
    }

    #[test]
    fn equivalent_index_formatting_and_quoted_identifiers_are_accepted() -> Result<()> {
        let db = Connection::open_in_memory()?;
        init_current_db(&db)?;
        db.execute_batch("DROP INDEX events_main; CREATE UNIQUE INDEX events_main ON events (network_id, author, seq) /* local formatting */ WHERE MAIN = 1;")?;
        validate_application_schema(&db)
    }

    #[test]
    fn missing_derived_objects_are_installed_without_changing_existing_rows() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("vibeface-derived-index-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let path = dir.join("node.sqlite3");
        {
            let db = Connection::open(&path)?;
            init_current_db(&db)?;
            for &(_, sql) in SUPERSEDED_INDEXES {
                db.execute_batch(sql)?;
            }
            for &(_, index) in DERIVED_INDEXES {
                db.execute_batch(&format!("DROP INDEX {index};"))?;
            }
            for &table in DERIVED_TABLES {
                db.execute_batch(&format!("DROP TABLE {table};"))?;
            }
            db.execute(
                "INSERT INTO identity_meta(key,value) VALUES('device','original-device')",
                [],
            )?;
        }
        let before = std::fs::read(&path)?;
        drop(Store::open_readonly(&path)?);
        assert_eq!(std::fs::read(&path)?, before);
        let store = Store::open(&path)?;
        let value: String = store.connection.query_row(
            "SELECT value FROM identity_meta WHERE key='device'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(value, "original-device");
        validate_application_schema(&store.connection)?;
        for &(name, _) in SUPERSEDED_INDEXES {
            let exists: bool = store.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name=?)",
                [name],
                |row| row.get(0),
            )?;
            assert!(!exists, "redundant index {name} was retained");
        }
        drop(store);
        drop(Store::open(&path)?);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn invalid_schema_is_not_modified_while_a_derived_index_is_missing() -> Result<()> {
        assert_schema_refused(
            &format!("{INITIAL_SCHEMA}\nDROP INDEX work_runs_reconcile; DROP INDEX events_main;"),
            "events_main",
        )?;
        assert_schema_refused(
            &format!(
                "{INITIAL_SCHEMA}\nDROP INDEX work_runs_reconcile; CREATE INDEX work_runs_reconcile ON work_runs(work_id);"
            ),
            "work_runs_reconcile",
        )?;
        assert_schema_refused(
            &format!("{INITIAL_SCHEMA}\nDROP TABLE memory_winner_chain; DROP INDEX events_main;"),
            "events_main",
        )?;
        assert_schema_refused(
            &INITIAL_SCHEMA.replace(
                "`winning` integer NOT NULL DEFAULT 0",
                "`winning` text NOT NULL DEFAULT 0",
            ),
            "memory_history_operations.winning",
        )
    }

    #[test]
    fn customized_index_is_preserved_when_redundant_former_indexes_are_removed() -> Result<()> {
        let db = Connection::open_in_memory()?;
        init_current_db(&db)?;
        for &(_, sql) in SUPERSEDED_INDEXES {
            db.execute_batch(sql)?;
        }
        db.execute_batch(
            "DROP INDEX messages_order; CREATE INDEX messages_order ON messages(role)",
        )?;
        install_derived_objects(&db)?;
        let sql: String = db.query_row(
            "SELECT sql FROM sqlite_schema WHERE name='messages_order'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            sql_tokens(&sql),
            sql_tokens("CREATE INDEX messages_order ON messages(role)")
        );
        assert_schema_refused(
            &format!(
                "{INITIAL_SCHEMA}\n{}; DROP INDEX events_main;",
                SUPERSEDED_INDEXES[0].1
            ),
            "events_main",
        )?;
        Ok(())
    }

    #[test]
    fn failed_derived_reconstruction_rolls_back_every_created_object() -> Result<()> {
        let db = Connection::open_in_memory()?;
        init_current_db(&db)?;
        for &table in DERIVED_TABLES {
            db.execute_batch(&format!("DROP TABLE {table};"))?;
        }
        db.execute_batch(
            "INSERT INTO networks(network_id,bundle) VALUES('network','{}');
             INSERT INTO events(network_id,author,seq,hash,scope_id,lamport,created_at_ms,seen_at_ms,envelope,main,effective,kind,causal_chain,causal_clock)
             VALUES('network','author',1,'event','conversation',1,1,1,'invalid signed envelope',1,1,'bot_changed','event','{}');",
        )?;
        assert!(install_derived_objects(&db).is_err());
        for &table in DERIVED_TABLES {
            let exists: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
                [table],
                |row| row.get(0),
            )?;
            assert!(!exists, "failed reconstruction retained {table}");
        }
        let envelope: String = db.query_row("SELECT envelope FROM events", [], |row| row.get(0))?;
        assert_eq!(envelope, "invalid signed envelope");
        Ok(())
    }

    #[test]
    fn current_schema_allows_extra_user_tables() -> Result<()> {
        let store = Store::open(":memory:")?;
        drop(store);

        let dir = std::env::temp_dir().join(format!(
            "vibeface-schema-guard-current-{}",
            uuid::Uuid::new_v4()
        ));
        crate::config::private_dir(&dir)?;
        let path = dir.join("node.sqlite3");
        {
            let db = Connection::open(&path)?;
            init_current_db(&db)?;
            db.execute("CREATE TABLE \"用户备注-1\" (note text NOT NULL)", [])?;
            db.execute("CREATE INDEX user_event_note ON events(subject)", [])?;
        }
        let store = Store::open(&path)?;
        let _version: u32 = store
            .connection
            .pragma_query_value(None, "user_version", |row| row.get(0))?;
        drop(store);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    // ----- one-time additive repair -----

    const OLD_SCHEMA: &str =
        include_str!("../../tests/fixtures/schema/core-v0.0.1-hourly.2026112117.sql");

    fn old_database(dir: &Path) -> Result<PathBuf> {
        crate::config::private_dir(dir)?;
        let path = dir.join("node.sqlite3");
        let db = Connection::open(&path)?;
        db.execute_batch(OLD_SCHEMA)?;
        db.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        db.execute_batch(
            "INSERT INTO identity_meta(key,value) VALUES('device','old-device');
             INSERT INTO messages(network_id,conversation_id,message_id,event_hash,rank,author,role,text,created_at_ms,attachments)
               VALUES('net','conv','m1','h1','r1','author','user','hello from the old build',1700000000000,'[]');
             INSERT INTO scheduler_sessions(conversation_id,scope,next_sequence,covers,owner_epoch,permission_version,shown)
               VALUES('conv','main',7,'[]',3,1,'[]');
             INSERT INTO scheduler_jobs(conversation_id,trigger,kind,sequence,basis,reply_to,message_id,state,tool_calls)
               VALUES('conv','t1','turn',1,'b','r','m1','queued',2);",
        )?;
        Ok(path)
    }

    fn scratch(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("vibeface-{label}-{}", uuid::Uuid::new_v4()))
    }

    fn backups(dir: &Path) -> Vec<PathBuf> {
        let mut found: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.contains(".pre-schema-repair-"))
            })
            .collect();
        found.sort();
        found
    }

    fn exists(db: &Connection, kind: &str, name: &str) -> bool {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type=? AND name=?)",
            [kind, name],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn has_column(db: &Connection, table: &str, column: &str) -> bool {
        db.prepare(&format!("PRAGMA table_info({table})"))
            .unwrap()
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .any(|name| name.unwrap() == column)
    }

    #[test]
    fn the_whitelist_is_exactly_what_the_real_old_schema_lacks() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(OLD_SCHEMA)?;
        let plan = additive_repair_plan(&db)?.expect("the old schema is repairable");
        assert_eq!(
            plan,
            [
                "ALTER TABLE \"messages\" ADD COLUMN \"quotes\" TEXT",
                "ALTER TABLE \"scheduler_sessions\" ADD COLUMN \"parked_at\" TEXT",
                "ALTER TABLE \"scheduler_jobs\" ADD COLUMN \"accepted_at_ms\" INTEGER NOT NULL DEFAULT 0",
                "ALTER TABLE \"scheduler_jobs\" ADD COLUMN \"retry_at_ms\" INTEGER NOT NULL DEFAULT 0",
                "ALTER TABLE \"scheduler_jobs\" ADD COLUMN \"start_failures\" INTEGER NOT NULL DEFAULT 0",
                "CREATE TABLE `scheduler_native_sessions` (`conversation_id` text NOT NULL, `scope` text NOT NULL, `provider` text NOT NULL, `native_id` text NOT NULL, `native_token` text NULL, `covers` text NOT NULL, `shown` text NOT NULL, `stable_fingerprint` text NOT NULL, `runtime_fingerprint` text NOT NULL, `parked_at` text NOT NULL, PRIMARY KEY (`conversation_id`, `scope`, `provider`))",
            ]
        );
        // Everything else the old schema lacks is a derived object the existing logic rebuilds.
        let mut derived = schema_mismatches(&db, true)?;
        derived.retain(|mismatch| {
            !ADDITIVE_COLUMNS
                .iter()
                .any(|(table, column)| *mismatch == format!("{table}.{column}: missing column"))
                && !ADDITIVE_TABLES
                    .iter()
                    .any(|table| *mismatch == format!("{table}: missing table"))
        });
        assert!(derived.is_empty(), "{derived:?}");
        for table in ["session_digests", "work_journal"] {
            assert!(DERIVED_TABLES.contains(&table));
            assert!(!exists(&db, "table", table));
        }
        Ok(())
    }

    #[test]
    fn a_real_old_database_is_repaired_started_and_keeps_its_data() -> Result<()> {
        let dir = scratch("schema-repair");
        let path = old_database(&dir)?;
        assert!(
            Store::open_readonly(&path).is_err(),
            "read-only open never repairs"
        );

        let store = Store::open(&path)?;
        validate_application_schema(&store.connection)?;
        let c = &store.connection;
        let device: String = c.query_row(
            "SELECT value FROM identity_meta WHERE key='device'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(device, "old-device");
        let (text, quotes): (String, Option<String>) = c.query_row(
            "SELECT text, quotes FROM messages WHERE message_id='m1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!((text.as_str(), quotes), ("hello from the old build", None));
        let (next, parked): (i64, Option<String>) = c.query_row(
            "SELECT next_sequence, parked_at FROM scheduler_sessions",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!((next, parked), (7, None));
        let job: (i64, i64, i64, i64) = c.query_row(
            "SELECT tool_calls, accepted_at_ms, retry_at_ms, start_failures FROM scheduler_jobs",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        assert_eq!(job, (2, 0, 0, 0));
        let parked_sessions: i64 =
            c.query_row("SELECT count(*) FROM scheduler_native_sessions", [], |r| {
                r.get(0)
            })?;
        assert_eq!(parked_sessions, 0);
        for table in ["session_digests", "work_journal"] {
            assert!(exists(c, "table", table), "{table} was not installed");
        }
        let version: u32 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        assert_eq!(version, SCHEMA_VERSION);
        drop(store);

        let saved = backups(&dir);
        assert_eq!(saved.len(), 1, "{saved:?}");
        let backup =
            Connection::open_with_flags(&saved[0], rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        assert!(!has_column(&backup, "messages", "quotes"));
        assert!(!exists(&backup, "table", "scheduler_native_sessions"));
        let kept: String =
            backup.query_row("SELECT text FROM messages WHERE message_id='m1'", [], |r| {
                r.get(0)
            })?;
        assert_eq!(kept, "hello from the old build");
        drop(backup);

        // Starting again changes nothing and takes no second backup.
        drop(Store::open(&path)?);
        drop(Store::open_readonly(&path)?);
        assert_eq!(backups(&dir), saved);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn any_difference_outside_the_whitelist_is_still_refused_untouched() -> Result<()> {
        for (label, extra, diagnostic) in [
            (
                "renamed column",
                "ALTER TABLE messages RENAME COLUMN target TO missing_target;",
                "messages.target",
            ),
            ("dropped index", "DROP INDEX events_main;", "events_main"),
            (
                "whitelisted column with another shape",
                "ALTER TABLE scheduler_jobs ADD COLUMN retry_at_ms TEXT;",
                "scheduler_jobs.retry_at_ms",
            ),
            (
                "whitelisted table with another shape",
                "CREATE TABLE scheduler_native_sessions (conversation_id text NOT NULL);",
                "scheduler_native_sessions",
            ),
            (
                "unrelated missing table",
                "DROP TABLE triage_queue;",
                "triage_queue",
            ),
        ] {
            let dir = scratch("schema-extra");
            let path = old_database(&dir)?;
            Connection::open(&path)?.execute_batch(extra)?;
            let before = std::fs::read(&path)?;
            let error = match Store::open(&path) {
                Ok(_) => panic!("{label}: accepted"),
                Err(error) => format!("{error:#}"),
            };
            assert!(error.contains("data_schema_mismatch"), "{label}: {error}");
            assert!(error.contains(diagnostic), "{label}: {error}");
            assert_eq!(
                std::fs::read(&path)?,
                before,
                "{label}: database was modified"
            );
            assert!(backups(&dir).is_empty(), "{label}: a backup was taken");
            std::fs::remove_dir_all(dir)?;
        }
        Ok(())
    }

    #[test]
    fn repeated_repair_runs_are_idempotent() -> Result<()> {
        let dir = scratch("schema-idempotent");
        let path = old_database(&dir)?;
        let mut db = Connection::open(&path)?;
        let backup = repair_additive_drift(&mut db, &path)?.expect("first run repairs");
        assert!(backup.exists());
        let shape = application_shape(&db)?;
        assert_eq!(repair_additive_drift(&mut db, &path)?, None);
        assert_eq!(repair_additive_drift(&mut db, &path)?, None);
        assert_eq!(application_shape(&db)?, shape);
        assert_eq!(backups(&dir), vec![backup]);

        let mut current = Connection::open_in_memory()?;
        init_current_db(&current)?;
        assert_eq!(
            repair_additive_drift(&mut current, Path::new("unused"))?,
            None
        );
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn a_failure_in_the_middle_of_the_repair_rolls_everything_back() -> Result<()> {
        let dir = scratch("schema-rollback");
        let path = old_database(&dir)?;
        let before = std::fs::read(&path)?;
        let mut db = Connection::open(&path)?;
        let mut applied = 0;
        let error = repair_additive_drift_with(&mut db, &path, &mut |step| {
            applied = step;
            if step == 4 {
                bail!("injected failure");
            }
            Ok(())
        })
        .expect_err("the injected failure must surface");
        assert_eq!(applied, 4, "DDL ran before the failure");
        let message = format!("{error:#}");
        assert!(
            message.contains("injected failure") && message.contains("rolled back"),
            "{message}"
        );
        for (table, column) in ADDITIVE_COLUMNS {
            assert!(
                !has_column(&db, table, column),
                "{table}.{column} survived the rollback"
            );
        }
        assert!(!exists(&db, "table", "scheduler_native_sessions"));
        drop(db);
        assert_eq!(
            std::fs::read(&path)?,
            before,
            "rollback left the database changed"
        );
        let saved = backups(&dir);
        assert_eq!(
            saved.len(),
            1,
            "the backup exists even though the repair failed"
        );
        assert!(message.contains(saved[0].to_str().unwrap()));

        // The same database repairs normally afterwards.
        drop(Store::open(&path)?);
        assert_eq!(backups(&dir).len(), 2);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}
