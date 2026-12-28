//! SQLite store for membership, signed Bot and ticket records, and local runs.
pub(crate) mod actor;
pub(crate) mod bots;
pub(crate) mod schema_guard;
pub(crate) mod tickets;

use crate::identity::{AuthorizationView, Member, NetworkState};
use crate::model::*;
use crate::net::{AddressRecord, SignedAddress};
use anyhow::{Context as _, Result, bail, ensure};
#[cfg(test)]
use rusqlite::TransactionBehavior;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use vibeface_bridge::platform::privatefs;

pub use crate::model::WriteState;
pub(crate) use actor::StoreActor;
pub(crate) use tickets::MAX_PULL_ENTRIES;

pub(crate) const INITIAL_SCHEMA: &str = include_str!("../migrations/1_initial.sql");
pub const SCHEMA_VERSION: u32 = 1;

pub struct Store {
    pub(crate) connection: Connection,
    pub(crate) data_dir: PathBuf,
    process_lock: Option<Arc<std::fs::File>>,
}

pub(crate) fn recovery_since_ms(
    connection: &Connection,
    recovery_key: &str,
) -> Result<Option<i64>> {
    let key = format!("recovery_since:{recovery_key}");
    let raw: Option<String> = connection
        .query_row("SELECT value FROM identity_meta WHERE key=?", [&key], |r| {
            r.get(0)
        })
        .optional()?;
    raw.map(|s| s.parse::<i64>().context("invalid recovery timestamp"))
        .transpose()
}

#[allow(dead_code)]
pub(crate) fn save_recovery_since_ms(
    connection: &Connection,
    recovery_key: &str,
    ts_ms: i64,
) -> Result<()> {
    let key = format!("recovery_since:{recovery_key}");
    connection.execute(
        "INSERT INTO identity_meta(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, ts_ms.to_string()],
    )?;
    Ok(())
}

pub(crate) fn reset_membership_state(
    connection: &Connection,
    previous: Option<&NetworkState>,
    next: &NetworkState,
) -> Result<()> {
    if previous.is_some_and(|p| p.genesis.network_id != next.genesis.network_id) {
        connection.execute("DELETE FROM invites", [])?;
    }
    Ok(())
}

pub(crate) fn network_from(connection: &Connection) -> Result<Option<NetworkId>> {
    Ok(connection
        .query_row("SELECT network_id FROM networks LIMIT 1", [], |r| r.get(0))
        .optional()?)
}

#[allow(dead_code)]
pub(crate) fn project_arc_cached(
    connection: &Connection,
    network_id: &str,
) -> Result<Arc<AuthorizationView>> {
    Ok(Arc::new(membership_view_from(connection, network_id)?))
}

pub(crate) fn membership_view_from(
    connection: &Connection,
    network_id: &str,
) -> Result<AuthorizationView> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT bundle FROM networks WHERE network_id=?",
            [network_id],
            |r| r.get(0),
        )
        .optional()?;
    let raw = raw.context("personal network membership is not installed")?;
    let state: NetworkState = serde_json::from_str(&raw)?;
    ensure!(
        state.genesis.network_id == network_id,
        "stored membership belongs to another network"
    );
    state.project()
}

pub(crate) fn install_trust_bundle_in(
    connection: &Connection,
    network_id: &str,
    state: &NetworkState,
) -> Result<bool> {
    ensure!(
        state.genesis.network_id == network_id,
        "membership belongs to another network"
    );
    let encoded = serde_json::to_string(state)?;
    let existing: Option<String> = connection
        .query_row(
            "SELECT bundle FROM networks WHERE network_id=?",
            [network_id],
            |r| r.get(0),
        )
        .optional()?;
    if existing.as_deref() == Some(encoded.as_str()) {
        return Ok(false);
    }
    let previous = existing
        .as_deref()
        .map(serde_json::from_str::<NetworkState>)
        .transpose()?;
    let merged = if let Some(prev) = previous.as_ref() {
        prev.merge(state)?
    } else {
        state.clone()
    };
    let merged_encoded = serde_json::to_string(&merged)?;
    if existing.as_deref() == Some(merged_encoded.as_str()) {
        return Ok(false);
    }
    reset_membership_state(connection, previous.as_ref(), &merged)?;
    connection.execute(
        "INSERT INTO networks(network_id,bundle) VALUES(?,?) ON CONFLICT(network_id) DO UPDATE SET bundle=excluded.bundle",
        params![network_id, merged_encoded],
    )?;
    Ok(true)
}

pub(crate) fn private_file_connection(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        privatefs::ensure_private(parent, "the database directory")?;
    }
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                privatefs::is_plain_file(&metadata),
                "database must be a regular file"
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            privatefs::create_new(path)?;
        }
        Err(error) => return Err(error.into()),
    }
    privatefs::restrict_file(path)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        let name = PathBuf::from(name);
        match std::fs::symlink_metadata(&name) {
            Ok(metadata) => {
                ensure!(
                    privatefs::is_plain_file(&metadata),
                    "database sidecar must be a regular file"
                );
                privatefs::restrict_file(&name)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(Connection::open_with_flags(
        path.canonicalize()?,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?)
}

fn data_dir_for(path: &Path) -> PathBuf {
    if path == Path::new(":memory:") {
        std::env::temp_dir().join(format!("vibeface-mem-{}", uuid::Uuid::new_v4()))
    } else {
        path.parent().unwrap_or(Path::new(".")).to_path_buf()
    }
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let connection = if path == Path::new(":memory:") {
            Connection::open_in_memory()?
        } else {
            private_file_connection(path)?
        };
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: u32 = connection.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        match version {
            0 => {
                let objects: i64 = connection.query_row(
                    "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
                    [],
                    |r| r.get(0),
                )?;
                ensure!(objects == 0, "unversioned database is not supported");
                connection.execute_batch(&format!(
                    "BEGIN IMMEDIATE;{INITIAL_SCHEMA}PRAGMA user_version = {SCHEMA_VERSION};COMMIT;"
                ))?;
            }
            SCHEMA_VERSION => {
                schema_guard::validate_application_schema(&connection)?;
            }
            _ => bail!(
                "unsupported database schema version {version}; initialize a fresh Node data directory"
            ),
        }
        connection.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;
             CREATE TEMP TABLE IF NOT EXISTS write_gate(state TEXT NOT NULL);
             DELETE FROM write_gate;
             INSERT INTO write_gate VALUES('writable');",
        )?;
        let store = Self {
            connection,
            data_dir: data_dir_for(path),
            process_lock: None,
        };
        if let Some(network) = store.network()? {
            membership_view_from(&store.connection, &network)?;
        }
        Ok(store)
    }

    pub fn open_readonly(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let metadata = std::fs::symlink_metadata(path)?;
        ensure!(
            privatefs::is_plain_file(&metadata),
            "database must be a regular file"
        );
        let connection = Connection::open_with_flags(
            path.canonicalize()?,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(Self {
            connection,
            data_dir: data_dir_for(path),
            process_lock: None,
        })
    }

    pub(crate) fn attach_process_lock(&mut self, lock: Arc<std::fs::File>) {
        self.process_lock = Some(lock);
    }

    #[cfg(test)]
    pub fn install_trust_bundle(&mut self, network_id: &str, state: &NetworkState) -> Result<bool> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = install_trust_bundle_in(&tx, network_id, state)?;
        tx.commit()?;
        Ok(changed)
    }

    pub fn trust_bundle(&self, network_id: &str) -> Result<Option<NetworkState>> {
        let raw: Option<String> = self
            .connection
            .query_row(
                "SELECT bundle FROM networks WHERE network_id=?",
                [network_id],
                |r| r.get(0),
            )
            .optional()?;
        raw.map(|s| Ok(serde_json::from_str(&s)?)).transpose()
    }

    pub fn network(&self) -> Result<Option<NetworkId>> {
        Ok(self
            .connection
            .query_row("SELECT network_id FROM networks LIMIT 1", [], |r| r.get(0))
            .optional()?)
    }

    pub fn authorize_node(&self, network_id: &str, device_id: &str) -> Result<Member> {
        membership_view_from(&self.connection, network_id)?.node(device_id)
    }

    pub fn peer_capabilities(&self, peer: &str) -> Result<Option<Value>> {
        let key = format!("peer_caps:{peer}");
        let raw: Option<String> = self
            .connection
            .query_row("SELECT value FROM identity_meta WHERE key=?", [&key], |r| {
                r.get(0)
            })
            .optional()?;
        raw.map(|s| Ok(serde_json::from_str(&s)?)).transpose()
    }

    pub fn keep_peer_capabilities(&self, peer: &str, capabilities: &Value) -> Result<()> {
        let key = format!("peer_caps:{peer}");
        self.connection.execute(
            "INSERT INTO identity_meta(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, serde_json::to_string(capabilities)?],
        )?;
        Ok(())
    }

    pub fn wrote_from_this_file(&self) -> Result<bool> {
        let row: Option<String> = self
            .connection
            .query_row(
                "SELECT value FROM identity_meta WHERE key='wrote_from_this_file'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(row.as_deref() == Some("true"))
    }

    pub fn record_write_file(&self) -> Result<()> {
        self.connection.execute(
            "INSERT INTO identity_meta(key,value) VALUES('wrote_from_this_file','true') ON CONFLICT(key) DO UPDATE SET value='true'",
            [],
        )?;
        Ok(())
    }

    pub fn set_write_state(&mut self, state: WriteState) -> Result<()> {
        self.connection.execute("DELETE FROM write_gate", [])?;
        self.connection
            .execute("INSERT INTO write_gate VALUES(?)", [state.as_str()])?;
        Ok(())
    }

    pub fn address_book(&self) -> Result<Vec<SignedAddress>> {
        let mut statement = self
            .connection
            .prepare("SELECT record FROM addresses ORDER BY device_id")?;
        let rows = statement.query_map([], |r| r.get::<_, String>(0))?;
        rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
    }

    /// Keeps the higher `seq` per device. Returns whether the stored record changed.
    pub fn save_address(
        &mut self,
        network: &str,
        record: &AddressRecord,
        signed: &SignedAddress,
    ) -> Result<bool> {
        let existing: Option<String> = self
            .connection
            .query_row(
                "SELECT record FROM addresses WHERE device_id=?",
                [&record.device_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(existing) = existing
            && serde_json::from_str::<SignedAddress>(&existing)?
                .open(network)?
                .seq
                >= record.seq
        {
            return Ok(false);
        }
        self.connection.execute(
            "INSERT INTO addresses(device_id,record) VALUES(?,?) ON CONFLICT(device_id) DO UPDATE SET record=excluded.record",
            params![record.device_id, serde_json::to_string(signed)?],
        )?;
        Ok(true)
    }

    pub fn forget_address(&mut self, device_id: &str) -> Result<()> {
        self.connection
            .execute("DELETE FROM addresses WHERE device_id=?", [device_id])?;
        Ok(())
    }

    /// A pending invite is bound to its original joiner, even before admission.
    pub fn relay_token_open(&self, token: &str, device: &str) -> Result<bool> {
        let view = self.public_state()?.project()?;
        if view.cutoff(device).is_some() || view.member(device).is_ok() {
            return Ok(false);
        }
        let mut statement = self.connection.prepare(
            "SELECT invite_hash FROM invites WHERE expires_at_ms>? AND epoch=?
             AND (status IS NULL OR (device_id=? AND status IN ('pending','confirming')))",
        )?;
        let hashes = statement.query_map(
            rusqlite::params![crate::clock::now_ms(), view.epoch, device],
            |r| r.get::<_, String>(0),
        )?;
        for hash in hashes {
            if crate::net::same_token(&crate::net::relay_token(&hash?), token) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod trust_bundle_tests {
    use super::*;
    use crate::crypto::LocalIdentity;

    #[test]
    fn install_trust_bundle_merges_and_never_rolls_back_revocations() -> Result<()> {
        let node = LocalIdentity::generate();
        let peer = LocalIdentity::generate();
        let old_state = node.sign_network_fixture(1, vec![node.device_id()?, peer.device_id()?])?;
        let network_id = old_state.genesis.network_id.clone();

        // Advance `newer_state` by revoking `peer` using the fixture admin.
        let admin = node.fixture_admin();
        let mut newer_state = old_state.clone();
        let view = newer_state.project()?;
        let revocation = crate::identity::Revocation::new(&peer.device_id()?, None)?;
        newer_state.append(crate::identity::GovernanceEvent::revoke(
            &admin, &view, revocation,
        )?)?;

        let mut store = Store::open(":memory:")?;
        store.install_trust_bundle(&network_id, &newer_state)?;
        assert!(
            store
                .authorize_node(&network_id, &peer.device_id()?)
                .is_err()
        );

        // Re-installing identical state returns false (no-op).
        assert!(!store.install_trust_bundle(&network_id, &newer_state)?);

        // Attempting to roll back to `old_state` merges monotonically: revocation stays intact!
        assert!(!store.install_trust_bundle(&network_id, &old_state)?);
        assert!(
            store
                .authorize_node(&network_id, &peer.device_id()?)
                .is_err(),
            "rollback must not restore revoked peer"
        );

        // Installing a state from another network is rejected.
        let other = peer.sign_network_fixture(1, vec![peer.device_id()?])?;
        assert!(store.install_trust_bundle(&network_id, &other).is_err());
        Ok(())
    }
}
