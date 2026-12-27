//! Last verified public membership evidence. It only authorizes local storage while offline.
use crate::{ClientAuthority, ClientKey, OfflineBlockReason, write_gate::WriteGate};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use vibeface_secure::membership::NetworkState;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CachedProfile {
    pub network_id: String,
    pub client_id: String,
    pub target_node: String,
    pub state: NetworkState,
    pub observed_at_ms: u64,
    pub write_gate: WriteGate,
    pub revoked: bool,
}

impl CachedProfile {
    pub fn verify_offline(&self, key: &ClientKey, target: &str) -> Result<ClientAuthority> {
        ensure!(
            key.network_id()
                .is_none_or(|network| network == self.network_id)
                && key.device_id() == self.client_id
                && target == self.target_node
                && self.state.genesis.network_id == self.network_id,
            "cached profile belongs to another network, client or target"
        );
        self.state.project_at(self.observed_at_ms)?.node(target)?;
        let view = self
            .state
            .project_at(vibeface_protocol::now_ms().max(self.observed_at_ms))?;
        let member = view.member(&self.client_id)?;
        let offline_block = if self.revoked {
            Some(OfflineBlockReason::Revoked)
        } else if !matches!(self.write_gate, WriteGate::Writable) {
            Some(OfflineBlockReason::WriteBlocked)
        } else {
            None
        };
        Ok(ClientAuthority {
            network_id: self.network_id.clone(),
            client_id: self.client_id.clone(),
            target_node: self.target_node.clone(),
            can_manage: member.manage,
            observed_at_ms: self.observed_at_ms,
            offline_block,
        })
    }
}
