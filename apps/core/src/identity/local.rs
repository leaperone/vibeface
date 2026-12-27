//! This Node's membership record, its one-time bootstrap capability, and join requests.
//!
//! A ticket's secret never reaches this database; invites are stored by `SHA256(secret)`.
//! A join request moves `pending → confirming → joined`, or ends `rejected`, `withdrawn` or
//! `expired`.

use super::{AuthorizationView, GovernanceAction, GovernanceEvent, IdentityKind, NetworkState};
use crate::crypto;
use crate::store::Store;
use crate::{clock::now_ms, crypto::random_hex};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use vibeface_secure::join::{InviteRecord, TICKET_LIFETIME_MS, invite_id, join_commit};

const MAX_PENDING_INVITES: i64 = 32;
const MAX_NODE_PENDING_INVITES: i64 = 8;
const CLOCK_SKEW_MS: i64 = 60_000;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BootstrapCapability {
    pub capability: String,
}
impl std::fmt::Debug for BootstrapCapability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BootstrapCapability")
            .field("capability", &"[redacted]")
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JoinStatus {
    Pending,
    Confirming,
    Joined,
    Rejected,
    Withdrawn,
    Expired,
}

/// What the joining device and management devices may see of one request.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct JoinRequest {
    pub join_id: String,
    pub status: JoinStatus,
    pub network_id: String,
    pub invite_id: String,
    pub device_id: String,
    pub kind: IdentityKind,
    pub name: String,
    pub commit: String,
    pub admin_id: Option<String>,
    pub admin_nonce: Option<String>,
    pub joiner_nonce: Option<String>,
    pub reason: Option<String>,
    pub expires_at_ms: i64,
}

/// Metadata-only view of a pending join request for local operators and MCP tools.
/// Deliberately omits `commit`, `admin_nonce`, and `joiner_nonce` so the 6-digit SAS
/// confirmation code cannot be computed outside a human manager client.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct JoinRequestSummary {
    pub join_id: String,
    pub status: JoinStatus,
    pub network_id: String,
    pub invite_id: String,
    pub device_id: String,
    pub kind: IdentityKind,
    pub name: String,
    pub admin_id: Option<String>,
    pub reason: Option<String>,
    pub expires_at_ms: i64,
}

impl From<JoinRequest> for JoinRequestSummary {
    fn from(r: JoinRequest) -> Self {
        Self {
            join_id: r.join_id,
            status: r.status,
            network_id: r.network_id,
            invite_id: r.invite_id,
            device_id: r.device_id,
            kind: r.kind,
            name: r.name,
            admin_id: r.admin_id,
            reason: r.reason,
            expires_at_ms: r.expires_at_ms,
        }
    }
}

/// What opening a link may tell its holder before anything is sent to a manager.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InviteState {
    Open,
    Used,
    Expired,
}

/// The joining device's request; `commit` is `SHA256(device_id ‖ joiner_nonce)`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Join {
    pub secret: String,
    pub public_key: String,
    pub kind: IdentityKind,
    pub name: String,
    pub commit: String,
}

impl Store {
    fn transaction<T>(
        &self,
        operation: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let tx =
            rusqlite::Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        let value = operation(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    pub fn bootstrap_capability(&self) -> Result<BootstrapCapability> {
        let capability = random_hex(32);
        self.transaction(|tx| {
            ensure!(!has_network_in(tx)?, "network already installed");
            let issued: i64 = tx.query_row(
                "SELECT COUNT(*) FROM identity_meta WHERE key='bootstrap_capability_hash'",
                [],
                |r| r.get(0),
            )?;
            ensure!(issued == 0, "bootstrap capability already issued");
            tx.execute(
                "INSERT INTO identity_meta(key,value) VALUES('bootstrap_capability_hash',?)",
                [crypto::digest(capability.as_bytes())],
            )?;
            Ok(())
        })?;
        Ok(BootstrapCapability { capability })
    }

    /// Issues the one-time bootstrap capability into `bootstrap_path` inside one Immediate
    /// transaction when no network exists and no capability has ever been issued yet.
    pub fn ensure_bootstrap_capability_file(&self, bootstrap_path: &std::path::Path) -> Result<()> {
        match std::fs::symlink_metadata(bootstrap_path) {
            Ok(metadata) => {
                ensure!(
                    !metadata.file_type().is_symlink(),
                    "bootstrap capability must not be a symlink"
                );
                return Ok(());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let capability = random_hex(32);
        let tx =
            rusqlite::Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        if has_network_in(&tx)? {
            return Ok(());
        }
        let issued: i64 = tx.query_row(
            "SELECT COUNT(*) FROM identity_meta WHERE key='bootstrap_capability_hash'",
            [],
            |r| r.get(0),
        )?;
        if issued > 0 {
            return Ok(());
        }
        tx.execute(
            "INSERT INTO identity_meta(key,value) VALUES('bootstrap_capability_hash',?)",
            [crypto::digest(capability.as_bytes())],
        )?;
        let payload = serde_json::to_vec(&BootstrapCapability { capability })?;
        vibeface_bridge::platform::privatefs::create_durable(bootstrap_path, &payload)?;
        if let Err(error) = tx.commit() {
            let _ = std::fs::remove_file(bootstrap_path);
            return Err(error.into());
        }
        Ok(())
    }

    pub fn verify_bootstrap_capability(&self, capability: &str) -> Result<()> {
        verify_bootstrap_in(&self.connection, capability)
    }

    /// Installs a genesis, or a recovered network, on a Node that has none yet.
    pub fn bootstrap_network(
        &self,
        state: NetworkState,
        capability: &str,
        client: &str,
    ) -> Result<AuthorizationView> {
        let view = state.project()?;
        // A recovery here waits like any other; its new manager is in the waiting directory.
        let members = view.pending.as_ref().map_or(&view.members, |p| &p.members);
        ensure!(
            members.iter().any(|m| m.device_id == client && m.manage),
            "management permission required"
        );
        self.transaction(|tx| {
            verify_bootstrap_in(tx, capability)?;
            save_state(tx, &state)?;
            tx.execute(
                "UPDATE identity_meta SET value='consumed:' || value WHERE key='bootstrap_capability_hash'",
                [],
            )?;
            Ok(())
        })?;
        Ok(view)
    }

    pub fn public_state(&self) -> Result<NetworkState> {
        let state = load_state(&self.connection)?;
        state.project()?;
        Ok(state)
    }

    /// Only reuse a verified projection when the read transaction sees the same signed history.
    pub(crate) fn authorize_display(
        &self,
        authority: &std::sync::Arc<NetworkState>,
        network: &str,
        local: &str,
    ) -> Result<()> {
        ensure!(
            load_state(&self.connection)? == **authority,
            "membership changed while reading the snapshot"
        );
        ensure!(
            authority.genesis.network_id == network,
            "wrong personal network"
        );
        crate::store::project_arc_cached(authority)?.node(local)?;
        Ok(())
    }

    pub fn recovery_since_ms(&self, recovery_key: &str) -> Result<Option<i64>> {
        crate::store::recovery_since_ms(&self.connection, recovery_key)
    }

    pub fn has_network(&self) -> Result<bool> {
        has_network_in(&self.connection)
    }

    /// Merges `incoming`; also returns whether the projections were rebuilt.
    pub fn install_state(&mut self, incoming: NetworkState) -> Result<(AuthorizationView, bool)> {
        incoming.project()?;
        self.transaction(|tx| {
            let next = if has_network_in(tx)? {
                load_state(tx)?.merge(&incoming)?
            } else {
                incoming
            };
            let view = next.project()?;
            let rebuilt = save_state(tx, &next)?;
            Ok((view, rebuilt))
        })
    }

    /// Registers a manager-signed invite; registering the same record again is a no-op.
    pub fn register_invite(&self, record: &InviteRecord, issuer: &str) -> Result<String> {
        self.register_invite_checked(record, issuer, true)
    }

    /// Registers a Node-signed invite; registering the same record again is a no-op.
    /// The joining device still requires manager approval via `approve_nonce` / `approve_grant`.
    pub fn register_node_invite(
        &self,
        record: &InviteRecord,
        node_device_id: &str,
    ) -> Result<String> {
        self.register_invite_checked(record, node_device_id, false)
    }

    fn register_invite_checked(
        &self,
        record: &InviteRecord,
        issuer: &str,
        require_manager: bool,
    ) -> Result<String> {
        record.verify()?;
        ensure!(
            record.issuer == issuer,
            "invite signer differs from this session"
        );
        let now = now_ms();
        ensure!(
            record.expires_at_ms > now
                && record.expires_at_ms <= now + TICKET_LIFETIME_MS + CLOCK_SKEW_MS,
            "invalid invite expiry"
        );
        let join_id = invite_id(&record.invite_hash)?;
        self.transaction(|tx| {
            let view = load_state(tx)?.project()?;
            ensure!(record.network_id == view.network_id, "invite belongs to another network");
            if require_manager {
                view.manager(issuer)?;
            } else {
                view.node(issuer)?;
            }
            let encoded = serde_json::to_string(record)?;
            if let Some(existing) = tx
                .query_row(
                    "SELECT record FROM invites WHERE invite_hash=?",
                    [&record.invite_hash],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                ensure!(existing == encoded, "invite was registered with another record");
                return Ok(());
            }
            let mut statement = tx.prepare(
                "SELECT json_extract(record, '$.issuer') FROM invites WHERE status IS NULL AND expires_at_ms>?",
            )?;
            let issuers = statement
                .query_map([now], |r| r.get::<_, Option<String>>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut manager_pending = 0i64;
            let mut node_pending = 0i64;
            for existing_issuer in issuers.into_iter().flatten() {
                if view.manager(&existing_issuer).is_ok() {
                    manager_pending += 1;
                } else {
                    node_pending += 1;
                }
            }
            if require_manager {
                ensure!(
                    manager_pending < MAX_PENDING_INVITES,
                    "too many pending invites"
                );
            } else {
                ensure!(
                    node_pending < MAX_NODE_PENDING_INVITES,
                    "too many pending node invites"
                );
            }
            tx.execute(
                "INSERT INTO invites(join_id,invite_hash,epoch,expires_at_ms,record) VALUES(?,?,?,?,?)",
                params![join_id, record.invite_hash, view.epoch, record.expires_at_ms, encoded],
            )?;
            Ok(())
        })?;
        Ok(join_id)
    }

    /// Consumes the ticket for one device; the same request retried returns the same `join_id`.
    pub fn join(&self, join: &Join, device: &str) -> Result<JoinRequest> {
        ensure!(
            join.public_key == device,
            "join key differs from this session"
        );
        super::validate_name(&join.name)?;
        super::validate_hash(&join.commit)?;
        let secret: [u8; 32] = hex::decode(&join.secret)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .context("invalid ticket secret")?;
        let invite_hash = vibeface_secure::join::invite_hash(&secret);
        let kind = serde_json::to_value(join.kind)?;
        let kind = kind.as_str().context("invalid device kind")?;
        let now = now_ms();
        self.transaction(|tx| {
            let view = load_state(tx)?.project()?;
            let row = load_request(tx, "invite_hash", &invite_hash)?
                .context("ticket is unknown or already expired")?;
            if row.status.is_some() {
                ensure!(
                    row.device_id.as_deref() == Some(device)
                        && row.kind.as_deref() == Some(kind)
                        && row.name.as_deref().is_some_and(|name| numbered_from(name, &join.name))
                        && row.commit.as_deref() == Some(join.commit.as_str()),
                    "ticket has already been used"
                );
                return row.view(&view, now);
            }
            ensure!(row.expires_at_ms > now && row.epoch == view.epoch, "ticket has expired");
            ensure!(
                view.cutoff(device).is_none() && view.member(device).is_err(),
                "device is already a member or was revoked"
            );
            let mut taken: Vec<String> = view.members.iter().map(|member| member.name.clone()).collect();
            let mut open = tx.prepare(
                "SELECT name FROM invites WHERE status IN ('pending','confirming') AND expires_at_ms>? AND name IS NOT NULL",
            )?;
            taken.extend(open.query_map([now], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?);
            let name = distinct_name(&join.name, &taken);
            tx.execute(
                "UPDATE invites SET device_id=?,kind=?,name=?,commit_hash=?,status='pending',expires_at_ms=? WHERE join_id=?",
                params![device, kind, name, join.commit, now + TICKET_LIFETIME_MS, row.join_id],
            )?;
            load_request(tx, "join_id", &row.join_id)?
                .context("join request vanished")?
                .view(&view, now)
        })
    }

    /// Whether `join` would still take this ticket from `device`, without taking it. Only the
    /// secret's holder can ask, and the answer is what `join` itself would refuse with.
    pub fn invite_state(&self, secret: &str, device: &str) -> Result<InviteState> {
        let secret: [u8; 32] = hex::decode(secret)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .context("invalid ticket secret")?;
        let invite_hash = vibeface_secure::join::invite_hash(&secret);
        let view = load_state(&self.connection)?.project()?;
        let now = now_ms();
        let Some(row) = load_request(&self.connection, "invite_hash", &invite_hash)? else {
            return Ok(InviteState::Expired);
        };
        if row.status.is_none() {
            return Ok(if row.expires_at_ms > now && row.epoch == view.epoch {
                InviteState::Open
            } else {
                InviteState::Expired
            });
        }
        let request = row.view(&view, now)?;
        Ok(match request.status {
            JoinStatus::Pending | JoinStatus::Confirming if request.device_id == device => {
                InviteState::Open
            }
            JoinStatus::Expired => InviteState::Expired,
            _ => InviteState::Used,
        })
    }

    /// The joining device's view; `reveal` opens its commitment once the admin nonce is known.
    pub fn join_status(
        &self,
        join_id: &str,
        device: &str,
        reveal: Option<&str>,
    ) -> Result<JoinRequest> {
        let now = now_ms();
        self.transaction(|tx| {
            let view = load_state(tx)?.project()?;
            let row = load_request(tx, "join_id", join_id)?.context("join request not found")?;
            ensure!(row.device_id.as_deref() == Some(device), "join request belongs to another device");
            let current = row.view(&view, now)?;
            if let Some(nonce) = reveal {
                match (&row.joiner_nonce, current.status) {
                    (Some(old), _) => ensure!(old == nonce, "a different nonce was already revealed"),
                    (None, JoinStatus::Confirming) => {
                        let matches = super::validate_hash(nonce).is_ok()
                            && join_commit(device, nonce).ok().as_deref() == row.commit.as_deref();
                        if matches {
                            tx.execute("UPDATE invites SET joiner_nonce=? WHERE join_id=?", params![nonce, join_id])?;
                        } else {
                            tx.execute(
                                "UPDATE invites SET status='rejected',reason='commitment_mismatch' WHERE join_id=?",
                                [join_id],
                            )?;
                        }
                    }
                    (None, _) => bail!("nothing to reveal in this state"),
                }
                return load_request(tx, "join_id", join_id)?
                    .context("join request vanished")?
                    .view(&view, now);
            }
            Ok(current)
        })
    }

    /// Requests a management device may approve; any manager may answer any request.
    pub fn pending_joins(&self, admin: &str) -> Result<Vec<JoinRequest>> {
        let view = load_state(&self.connection)?.project()?;
        view.manager(admin)?;
        self.list_pending_joins(&view)
    }

    /// Pending join requests visible to an admitted Node's local operator (read-only metadata,
    /// without SAS nonces or commitments).
    pub fn operator_pending_joins(&self, node_device_id: &str) -> Result<Vec<JoinRequestSummary>> {
        let view = load_state(&self.connection)?.project()?;
        view.node(node_device_id)?;
        Ok(self
            .list_pending_joins(&view)?
            .into_iter()
            .map(JoinRequestSummary::from)
            .collect())
    }

    fn list_pending_joins(&self, view: &AuthorizationView) -> Result<Vec<JoinRequest>> {
        let now = now_ms();
        let mut statement = self.connection.prepare(
            "SELECT join_id FROM invites WHERE status IN ('pending','confirming') AND expires_at_ms>? ORDER BY expires_at_ms",
        )?;
        let ids = statement
            .query_map([now], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut open = Vec::new();
        for id in &ids {
            if let Some(row) = load_request(&self.connection, "join_id", id)? {
                let request = row.view(view, now)?;
                if matches!(request.status, JoinStatus::Pending | JoinStatus::Confirming) {
                    open.push(request);
                }
            }
        }
        Ok(open)
    }

    /// The joining device takes back its own request; once it ended, the reply says how.
    pub fn withdraw_join(&self, join_id: &str, device: &str) -> Result<JoinRequest> {
        let now = now_ms();
        self.transaction(|tx| {
            let view = load_state(tx)?.project()?;
            let row = load_request(tx, "join_id", join_id)?.context("join request not found")?;
            ensure!(
                row.device_id.as_deref() == Some(device),
                "join request belongs to another device"
            );
            let current = row.view(&view, now)?;
            if !matches!(current.status, JoinStatus::Pending | JoinStatus::Confirming) {
                return Ok(current);
            }
            tx.execute(
                "UPDATE invites SET status='withdrawn',reason='withdrawn' WHERE join_id=?",
                [join_id],
            )?;
            load_request(tx, "join_id", join_id)?
                .context("join request vanished")?
                .view(&view, now)
        })
    }

    /// First approval step: this manager's fresh nonce, sent only after the commitment exists.
    pub fn approve_nonce(&self, join_id: &str, admin: &str, nonce: &str) -> Result<JoinRequest> {
        super::validate_hash(nonce)?;
        let now = now_ms();
        self.transaction(|tx| {
            let view = load_state(tx)?.project()?;
            view.manager(admin)?;
            let row = load_request(tx, "join_id", join_id)?.context("join request not found")?;
            let current = row.view(&view, now)?;
            match current.status {
                JoinStatus::Pending => {
                    tx.execute(
                        "UPDATE invites SET status='confirming',admin_id=?,admin_nonce=? WHERE join_id=?",
                        params![admin, nonce, join_id],
                    )?;
                    load_request(tx, "join_id", join_id)?
                        .context("join request vanished")?
                        .view(&view, now)
                }
                JoinStatus::Confirming
                    if row.admin_id.as_deref() == Some(admin)
                        && row.admin_nonce.as_deref() == Some(nonce) =>
                {
                    Ok(current)
                }
                _ => bail!("join request is not waiting for this approval"),
            }
        })
    }

    /// Second approval step: the manager's signed grant for exactly the requested device.
    pub fn approve_grant(
        &self,
        join_id: &str,
        admin: &str,
        event: GovernanceEvent,
    ) -> Result<(JoinRequest, NetworkState)> {
        let now = now_ms();
        let hash = event.hash()?;
        self.transaction(|tx| {
            let mut state = load_state(tx)?;
            let view = state.project()?;
            let row = load_request(tx, "join_id", join_id)?.context("join request not found")?;
            let current = row.view(&view, now)?;
            if current.status == JoinStatus::Joined {
                ensure!(
                    row.grant_hash.as_deref() == Some(hash.as_str()),
                    "join completed with another grant"
                );
                return Ok((current, state));
            }
            ensure!(
                current.status != JoinStatus::Withdrawn,
                "the new device withdrew this join request"
            );
            ensure!(
                current.status == JoinStatus::Confirming && row.joiner_nonce.is_some(),
                "the new device has not confirmed its short code yet"
            );
            ensure!(
                event.issuer == admin && row.admin_id.as_deref() == Some(admin),
                "only the manager that started the confirmation can approve it"
            );
            let GovernanceAction::Grant { member } = &event.action else {
                bail!("approval requires a grant")
            };
            ensure!(
                member.device_id == current.device_id
                    && member.kind == current.kind
                    && member.name == current.name,
                "grant differs from the join request"
            );
            state.append(event)?;
            ensure!(
                state.project()?.member(&current.device_id).is_ok(),
                "grant did not admit the device"
            );
            save_state(tx, &state)?;
            tx.execute(
                "UPDATE invites SET status='joined',grant_hash=? WHERE join_id=?",
                params![hash, join_id],
            )?;
            let joined = load_request(tx, "join_id", join_id)?
                .context("join request vanished")?
                .view(&state.project()?, now)?;
            Ok((joined, state))
        })
    }

    /// Whether this Node holds the invite the join came through.
    pub fn holds_join(&self, join_id: &str) -> Result<bool> {
        Ok(load_request(&self.connection, "join_id", join_id)?.is_some())
    }

    pub fn reject_join(&self, join_id: &str, admin: &str) -> Result<JoinRequest> {
        let now = now_ms();
        self.transaction(|tx| {
            let view = load_state(tx)?.project()?;
            view.manager(admin)?;
            let row = load_request(tx, "join_id", join_id)?.context("join request not found")?;
            match row.view(&view, now)?.status {
                JoinStatus::Pending | JoinStatus::Confirming => {
                    tx.execute(
                        "UPDATE invites SET status='rejected',reason='rejected' WHERE join_id=?",
                        [join_id],
                    )?;
                }
                JoinStatus::Rejected => {}
                _ => bail!("join request can no longer be rejected"),
            }
            load_request(tx, "join_id", join_id)?
                .context("join request vanished")?
                .view(&view, now)
        })
    }
}

struct Row {
    join_id: String,
    epoch: u64,
    expires_at_ms: i64,
    device_id: Option<String>,
    kind: Option<String>,
    name: Option<String>,
    commit: Option<String>,
    status: Option<String>,
    admin_id: Option<String>,
    admin_nonce: Option<String>,
    joiner_nonce: Option<String>,
    reason: Option<String>,
    grant_hash: Option<String>,
}

impl Row {
    fn view(&self, view: &AuthorizationView, now: i64) -> Result<JoinRequest> {
        let stored = self.status.as_deref().context("ticket has not been used")?;
        let mut status: JoinStatus = serde_json::from_value(serde_json::json!(stored))?;
        let device = self.device_id.as_deref().context("join device missing")?;
        // A device that got in another way, or was removed, can no longer be admitted by this one.
        if matches!(status, JoinStatus::Pending | JoinStatus::Confirming)
            && (self.expires_at_ms <= now
                || self.epoch != view.epoch
                || view.member(device).is_ok()
                || view.cutoff(device).is_some())
        {
            status = JoinStatus::Expired;
        }
        Ok(JoinRequest {
            join_id: self.join_id.clone(),
            status,
            network_id: view.network_id.clone(),
            invite_id: self.join_id.clone(),
            device_id: device.to_owned(),
            kind: serde_json::from_value(serde_json::json!(self.kind))?,
            name: self.name.clone().unwrap_or_default(),
            commit: self.commit.clone().context("join commit missing")?,
            admin_id: self.admin_id.clone(),
            admin_nonce: self.admin_nonce.clone(),
            joiner_nonce: self.joiner_nonce.clone(),
            reason: self.reason.clone(),
            expires_at_ms: self.expires_at_ms,
        })
    }
}

/// `asked`, or the first `asked N` from 2 up that no device in `taken` already has, so two
/// devices that kept their suggested name stay apart in the approval card and the device list.
fn distinct_name(asked: &str, taken: &[String]) -> String {
    let free = |name: &str| !taken.iter().any(|other| other == name);
    if free(asked) {
        return asked.to_owned();
    }
    (2..)
        .map(|n| {
            let suffix = format!(" {n}");
            let mut end = asked.len().min(128 - suffix.len());
            while !asked.is_char_boundary(end) {
                end -= 1;
            }
            format!("{}{suffix}", &asked[..end])
        })
        .find(|name| free(name))
        .expect("numbers outlast the taken names")
}

/// Whether `stored` is what [`distinct_name`] made of `asked`, so a retried join still matches.
fn numbered_from(stored: &str, asked: &str) -> bool {
    stored == asked
        || stored.rsplit_once(' ').is_some_and(|(base, n)| {
            let cut = asked.len() + 1 + n.len() > 128;
            n.parse::<u32>().is_ok_and(|n| n >= 2)
                && (base == asked || cut && !base.is_empty() && asked.starts_with(base))
        })
}

fn load_request(conn: &Connection, column: &str, value: &str) -> Result<Option<Row>> {
    let column = match column {
        "join_id" => "join_id",
        "invite_hash" => "invite_hash",
        _ => bail!("invalid join lookup"),
    };
    Ok(conn
        .query_row(
            &format!(
                "SELECT join_id,epoch,expires_at_ms,device_id,kind,name,commit_hash,status,admin_id,admin_nonce,joiner_nonce,reason,grant_hash FROM invites WHERE {column}=?"
            ),
            [value],
            |r| {
                Ok(Row {
                    join_id: r.get(0)?,
                    epoch: r.get(1)?,
                    expires_at_ms: r.get(2)?,
                    device_id: r.get(3)?,
                    kind: r.get(4)?,
                    name: r.get(5)?,
                    commit: r.get(6)?,
                    status: r.get(7)?,
                    admin_id: r.get(8)?,
                    admin_nonce: r.get(9)?,
                    joiner_nonce: r.get(10)?,
                    reason: r.get(11)?,
                    grant_hash: r.get(12)?,
                })
            },
        )
        .optional()?)
}

fn load_state(conn: &Connection) -> Result<NetworkState> {
    let network = crate::store::network_from(conn)?.context("personal network is not installed")?;
    let encoded: String = conn.query_row(
        "SELECT bundle FROM networks WHERE network_id=?",
        [&network],
        |r| r.get(0),
    )?;
    let state: NetworkState = serde_json::from_str(&encoded)?;
    ensure!(
        state.genesis.network_id == network,
        "stored membership network mismatch"
    );
    Ok(state)
}
fn save_state(conn: &Connection, state: &NetworkState) -> Result<bool> {
    crate::store::install_trust_bundle_in(conn, &state.genesis.network_id, state)
}
fn has_network_in(conn: &Connection) -> Result<bool> {
    Ok(crate::store::network_from(conn)?.is_some())
}
fn verify_bootstrap_in(conn: &Connection, capability: &str) -> Result<()> {
    super::validate_hash(capability)?;
    ensure!(!has_network_in(conn)?, "network already installed");
    let expected: String = conn
        .query_row(
            "SELECT value FROM identity_meta WHERE key='bootstrap_capability_hash'",
            [],
            |r| r.get(0),
        )
        .context("bootstrap capability unavailable")?;
    ensure!(
        !expected.starts_with("consumed:") && crypto::digest(capability.as_bytes()) == expected,
        "invalid bootstrap capability"
    );
    Ok(())
}

#[cfg(test)]
#[path = "local_tests.rs"]
mod tests;
