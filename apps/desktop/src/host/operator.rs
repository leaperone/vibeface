//! Account-owned Node settings via the local operator maintenance socket.
use super::DesktopHost;
use anyhow::Result;
use serde_json::{Value, json};
use std::fmt;
use vibeface_bridge::platform::ipc::Endpoint;
use vibeface_control::maintenance;

#[derive(Debug)]
pub struct OperatorOutcomeUnknown(pub String);

impl fmt::Display for OperatorOutcomeUnknown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for OperatorOutcomeUnknown {}

pub enum NodeOperatorRead {
    NodeSettings,
    RelaySettings,
    Diagnostics,
}

pub enum NodeOperatorChange {
    ConfigureNode(Value),
    ConfigureProvider(Value),
    ConfigureRelay(Value),
}

impl DesktopHost {
    pub async fn operator_read(
        &self,
        data_dir: &std::path::Path,
        req: NodeOperatorRead,
    ) -> Result<Value> {
        let method = match req {
            NodeOperatorRead::NodeSettings => "node_settings",
            NodeOperatorRead::RelaySettings => "relay_settings",
            NodeOperatorRead::Diagnostics => "diagnostics",
        };
        let endpoint = Endpoint::in_private_dir(data_dir, "maintenance.sock")?;
        maintenance::call(endpoint.path(), method, json!({})).await
    }

    pub async fn operator_change(
        &self,
        data_dir: &std::path::Path,
        req: NodeOperatorChange,
    ) -> Result<Value> {
        let (method, params) = match req {
            NodeOperatorChange::ConfigureNode(p) => ("configure_node", p),
            NodeOperatorChange::ConfigureProvider(p) => ("configure_provider", p),
            NodeOperatorChange::ConfigureRelay(p) => ("configure_relay", p),
        };
        let endpoint = Endpoint::in_private_dir(data_dir, "maintenance.sock")?;
        maintenance::call(endpoint.path(), method, params).await
    }
}
