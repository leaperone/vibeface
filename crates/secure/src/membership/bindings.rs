//! JSON adapters and the single WASM export implementation of the membership API.

#![allow(clippy::disallowed_methods)] // TODO: migrate remaining Mutex::lock call sites to vibeface_protocol::lock

use super::projection::Epoch;
use super::{
    AuthorizationView, Directory, Genesis, GovernanceAction, GovernanceEvent, Member, NetworkState,
    RECOVERY_INCOMPLETE, RootCheckpoint, now_ms,
};
use crate::Identity;
use anyhow::{Result, ensure};
use std::collections::VecDeque;
use std::sync::{Arc, LazyLock, Mutex};
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::prelude::*;

const VERIFY_CACHE_LIMIT: usize = 8;
const VERIFY_CACHE_MAX_BYTES: usize = 4 * 1024 * 1024;

struct CachedVerification {
    expected_network: String,
    state_json: String,
    state: Arc<NetworkState>,
    view: Arc<AuthorizationView>,
    view_json: Arc<String>,
    epochs: Arc<Vec<Epoch>>,
    valid_from_ms: u64,
    valid_until_ms: Option<u64>,
}

impl CachedVerification {
    fn approx_bytes(&self) -> usize {
        self.expected_network.len() + self.state_json.len() + self.view_json.len()
    }
}

static VERIFY_CACHE: LazyLock<Mutex<VecDeque<CachedVerification>>> =
    LazyLock::new(|| Mutex::new(VecDeque::with_capacity(VERIFY_CACHE_LIMIT)));

fn js<T>(result: Result<T>) -> crate::Result<T> {
    Ok(result?)
}

/// Builds a genesis with the unlocked recovery root; the browser then seals that root.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen(js_name = createGenesis))]
pub fn create_genesis(
    root: &Identity,
    first_client_json: &str,
    first_node_json: &str,
) -> crate::Result<String> {
    js((|| {
        let genesis = Genesis::create(
            root,
            serde_json::from_str(first_client_json)?,
            serde_json::from_str(first_node_json)?,
        )?;
        Ok(serde_json::to_string(&genesis)?)
    })())
}

/// Canonical bytes of an unsigned governance event; sign with `signingMessage("identity-governance", ...)`.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen(js_name = governancePayload))]
pub fn governance_payload(event_json: &str) -> crate::Result<Vec<u8>> {
    js((|| {
        serde_json::from_str::<GovernanceEvent>(event_json)?.signing_bytes()
    })())
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen)]
pub struct VerifiedMembership {
    state: Arc<NetworkState>,
    view: Arc<AuthorizationView>,
    view_json: Arc<String>,
    epochs: Arc<Vec<Epoch>>,
    now: u64,
}

/// `now`: the Node's clock as its last answer gave it, so both sides see the same epoch in
/// effect; this process's clock when absent.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen(js_name = verifyMembership))]
pub fn verify_membership(
    state_json: &str,
    expected_network: &str,
    now: Option<f64>,
) -> crate::Result<VerifiedMembership> {
    js((|| {
        ensure!(
            state_json.len() <= crate::MAX_APPLICATION_MESSAGE,
            "identity payload too large"
        );
        let now = now.map_or_else(now_ms, |now| now as u64);
        if let Ok(mut cache) = VERIFY_CACHE.lock()
            && let Some(position) = cache.iter().position(|entry| {
                entry.expected_network == expected_network
                    && entry.state_json == state_json
                    && now >= entry.valid_from_ms
                    && entry.valid_until_ms.is_none_or(|until| now < until)
            })
        {
            let entry = cache.remove(position).expect("cached entry exists");
            let verified = VerifiedMembership {
                state: Arc::clone(&entry.state),
                view: Arc::clone(&entry.view),
                view_json: Arc::clone(&entry.view_json),
                epochs: Arc::clone(&entry.epochs),
                now,
            };
            cache.push_back(entry);
            return Ok(verified);
        }
        let state: NetworkState = serde_json::from_str(state_json)?;
        ensure!(
            state.genesis.network_id == expected_network,
            "membership belongs to another personal network"
        );
        let epochs = state.epochs(now)?;
        let (view, valid_from_ms, valid_until_ms) =
            state.project_epochs_with_validity(&epochs, now);
        let view_json = Arc::new(serde_json::to_string(&view)?);
        let state = Arc::new(state);
        let view = Arc::new(view);
        let epochs = Arc::new(epochs);
        let entry_bytes = expected_network.len() + state_json.len() + view_json.len();
        if entry_bytes <= VERIFY_CACHE_MAX_BYTES
            && let Ok(mut cache) = VERIFY_CACHE.lock()
        {
            if let Some(position) = cache.iter().position(|entry| {
                entry.expected_network == expected_network && entry.state_json == state_json
            }) {
                cache.remove(position);
            }
            let mut cached_bytes: usize = cache.iter().map(CachedVerification::approx_bytes).sum();
            while cache.len() >= VERIFY_CACHE_LIMIT
                || cached_bytes + entry_bytes > VERIFY_CACHE_MAX_BYTES
            {
                let Some(evicted) = cache.pop_front() else {
                    break;
                };
                cached_bytes = cached_bytes.saturating_sub(evicted.approx_bytes());
            }
            cache.push_back(CachedVerification {
                expected_network: expected_network.to_owned(),
                state_json: state_json.to_owned(),
                state: Arc::clone(&state),
                view: Arc::clone(&view),
                view_json: Arc::clone(&view_json),
                epochs: Arc::clone(&epochs),
                valid_from_ms,
                valid_until_ms,
            });
        }
        Ok(VerifiedMembership {
            state,
            view,
            view_json,
            epochs,
            now,
        })
    })())
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen)]
impl VerifiedMembership {
    #[cfg_attr(target_arch = "wasm32", wasm_bindgen(js_name = viewJson))]
    pub fn view_json(&self) -> crate::Result<String> {
        Ok((*self.view_json).clone())
    }

    #[cfg_attr(target_arch = "wasm32", wasm_bindgen(js_name = stateJson))]
    pub fn state_json(&self) -> crate::Result<String> {
        Ok(serde_json::to_string(self.state.as_ref())?)
    }

    /// An unsigned `GovernanceEvent` for `{"type":"grant",...}`, `{"type":"revoke",...}`,
    /// `{"type":"veto","checkpoint":...,"at_ms":...}` or the same shape with `"type":"approve"`.
    #[cfg_attr(target_arch = "wasm32", wasm_bindgen(js_name = governanceTemplate))]
    pub fn governance_template(&self, issuer: &str, action_json: &str) -> crate::Result<String> {
        js((|| {
            let action: GovernanceAction = serde_json::from_str(action_json)?;
            if let GovernanceAction::Veto { checkpoint, .. }
            | GovernanceAction::Approve { checkpoint, .. } = &action
            {
                self.state.ensure_checkpoint_voter(checkpoint, issuer)?;
            }
            let event = GovernanceEvent::unsigned(&self.view, issuer, action)?;
            Ok(serde_json::to_string(&event)?)
        })())
    }

    /// The next recovery checkpoint, handing recovery to `next`. `heads_json` is
    /// `{device: [seq, hash]}` from a Node's log; each current Node left out keeps what it wrote
    /// up to there. The checkpoint names this state's management heads of the root's epoch, so
    /// the state must be the Node's (`recovery_state`) or the file's whole history.
    #[cfg_attr(target_arch = "wasm32", wasm_bindgen(js_name = createRecoveryCheckpoint))]
    pub fn create_recovery_checkpoint(
        &self,
        root: &Identity,
        next: &str,
        members_json: &str,
        heads_json: &str,
    ) -> crate::Result<String> {
        js((|| {
            let root_id = root.device_id();
            NetworkState::check_root_epochs(&self.epochs, &root_id, false)?;
            let mut members: Vec<Member> = serde_json::from_str(members_json)?;
            let mut retired = self
                .view
                .retire(&members, &serde_json::from_str(heads_json)?)?;
            members.sort_by(|a, b| a.device_id.cmp(&b.device_id));
            retired.sort_by(|a, b| a.device_id.cmp(&b.device_id));
            let heads = self
                .epochs
                .iter()
                .find(|epoch| epoch.key == root_id)
                .map(|epoch| epoch.view.heads.clone())
                .unwrap_or_default();
            let checkpoint = RootCheckpoint::create(
                self.state.network_id(),
                self.state.epoch() + 1,
                root,
                next,
                Some(Directory { members, retired }),
                heads,
                self.now,
            )?;
            let mut next_state = self.state.as_ref().clone();
            next_state.checkpoints.push(checkpoint.clone());
            ensure!(
                !next_state
                    .epochs(self.now)?
                    .last()
                    .is_some_and(|epoch| epoch.incomplete),
                RECOVERY_INCOMPLETE
            );
            Ok(serde_json::to_string(&checkpoint)?)
        })())
    }

    /// The next checkpoint, handing recovery to `next` without touching the directory.
    #[cfg_attr(target_arch = "wasm32", wasm_bindgen(js_name = createKeyRotation))]
    pub fn create_key_rotation(&self, root: &Identity, next: &str) -> crate::Result<String> {
        js((|| {
            let root_id = root.device_id();
            NetworkState::check_root_epochs(&self.epochs, &root_id, true)?;
            let checkpoint = RootCheckpoint::rotation(&self.state, root, next, self.now)?;
            self.state
                .validate_rotation_on_epochs(&self.epochs, &root_id, &checkpoint)?;
            Ok(serde_json::to_string(&checkpoint)?)
        })())
    }
}
