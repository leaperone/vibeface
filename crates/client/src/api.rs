//! Typed client for Vibeface linear tickets, persistent named bots, stateless node chat,
//! remote node/provider configuration, membership, and Node operator commands.
use crate::{
    ClientKey, Connection, Endpoint, Entry,
    replay::{Notices, Vector},
};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use vibeface_protocol::tickets::{
    NodeChatRequest, NodeChatResponse, TicketDetail, TicketLogsResponse, TicketState, TicketSummary,
};

/// A member Node visible on the personal network.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeInfo {
    pub device_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub local: bool,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub revoked: bool,
    #[serde(default)]
    pub max_seq: u64,
    #[serde(default)]
    pub head_hash: String,
    #[serde(default)]
    pub capabilities: Option<Value>,
}

/// Parameters for creating a linear ticket on a target Node.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TicketCreateRequest {
    pub title: String,
    pub prompt: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_ref: Option<String>,
}

/// Parameters for updating a provider configuration on a target Node.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProviderConfigureRequest {
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_model: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bin: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_local: Option<bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, Option<String>>,
}

/// A subscription acknowledgement from the connected Node.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubscriptionAck {
    pub subscribed: bool,
    #[serde(default)]
    pub vector: Vector,
    #[serde(default)]
    pub behind: bool,
    #[serde(default)]
    pub replay: String,
    #[serde(default)]
    pub notices: Option<Notices>,
}

/// Thin typed wrapper over a live `Connection`.
#[derive(Clone)]
pub struct Client {
    connection: Connection,
}

impl Client {
    pub fn new(connection: Connection) -> Self {
        Self { connection }
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    pub async fn connect_entry(entry: &Entry, key: &ClientKey) -> Result<Self> {
        let conn = Connection::open(&entry.origin, &key.identity, &entry.node_id).await?;
        Ok(Self { connection: conn })
    }

    pub async fn connect_endpoint(endpoint: &Endpoint, key: &ClientKey) -> Result<Self> {
        let conn = Connection::open_endpoint(endpoint, &key.identity).await?;
        Ok(Self { connection: conn })
    }

    pub async fn raw_call(&self, method: &str, params: Value) -> Result<Value> {
        self.connection.call(method, params).await
    }

    pub async fn rpc(&self, method: &str, params: Value) -> Result<Value> {
        let mut payload = match params {
            Value::Object(map) => map,
            Value::Null => serde_json::Map::new(),
            _ => anyhow::bail!("rpc params for '{method}' must be a JSON object"),
        };
        payload.insert("method".into(), Value::String(method.to_owned()));
        self.connection.call("rpc", Value::Object(payload)).await
    }

    pub async fn subscribe(
        &self,
        vector: &Vector,
        notices: Option<&Notices>,
    ) -> Result<SubscriptionAck> {
        let params = crate::replay::subscribe_params(vector, notices);
        let value = self.connection.call("subscribe", params).await?;
        serde_json::from_value(value).context("invalid subscribe response")
    }

    pub async fn nodes(&self) -> Result<Vec<NodeInfo>> {
        let value = self.rpc("nodes", json!({})).await?;
        let nodes = value
            .get("nodes")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        serde_json::from_value(nodes).context("invalid nodes response")
    }

    pub async fn node_settings(&self, target_node: Option<&str>) -> Result<Value> {
        let params = match target_node {
            Some(node) => json!({ "target_node": node }),
            None => json!({}),
        };
        self.rpc("node_settings", params).await
    }

    pub async fn configure_node(
        &self,
        target_node: Option<&str>,
        roots: Vec<PathBuf>,
    ) -> Result<Value> {
        let mut params = json!({ "roots": roots });
        if let Some(node) = target_node {
            params["target_node"] = json!(node);
        }
        self.rpc("configure_node", params).await
    }

    pub async fn configure_provider(&self, req: ProviderConfigureRequest) -> Result<Value> {
        let params = serde_json::to_value(req)?;
        self.rpc("configure_provider", params).await
    }

    pub async fn probe_providers(
        &self,
        target_node: Option<&str>,
        provider: Option<&str>,
    ) -> Result<Value> {
        let mut params = json!({});
        if let Some(node) = target_node {
            params["target_node"] = json!(node);
        }
        if let Some(p) = provider {
            params["provider"] = json!(p);
        }
        self.rpc("probe_providers", params).await
    }

    pub async fn ticket_create(&self, req: TicketCreateRequest) -> Result<TicketDetail> {
        let params = serde_json::to_value(req)?;
        let value = self.rpc("ticket_create", params).await?;
        serde_json::from_value(value).context(vibeface_protocol::OutcomeUnknown(
            "invalid ticket_create response; check the original ticket".into(),
        ))
    }

    pub async fn ticket_list(
        &self,
        state: Option<TicketState>,
        target_node: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<TicketSummary>> {
        let mut params = json!({});
        if let Some(s) = state {
            params["state"] = json!(s);
        }
        if let Some(t) = target_node {
            params["target_node"] = json!(t);
        }
        if let Some(l) = limit {
            params["limit"] = json!(l);
        }
        let value = self.rpc("ticket_list", params).await?;
        let items = value
            .get("tickets")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        serde_json::from_value(items).context("invalid ticket_list response")
    }

    /// Reconcile a write against the original target, including tickets outside the latest page.
    pub async fn ticket_receipt(
        &self,
        target_node: &str,
        call_ref: &str,
    ) -> Result<Option<TicketSummary>> {
        vibeface_protocol::validate_id(call_ref).map_err(anyhow::Error::msg)?;
        ensure!(!target_node.is_empty(), "ticket receipt needs a target");
        let response = self
            .rpc(
                "ticket_list",
                json!({"target_node":target_node, "call_ref":call_ref}),
            )
            .await?;
        let items: Vec<TicketSummary> = serde_json::from_value(
            response
                .get("tickets")
                .cloned()
                .context("missing tickets")?,
        )?;
        ensure!(
            items.len() <= 1
                && items
                    .iter()
                    .all(|t| t.call_ref == call_ref && t.target_node == target_node),
            "unexpected ticket receipt"
        );
        Ok(items.into_iter().next())
    }

    pub async fn ticket_get(&self, ticket_id: &str) -> Result<TicketDetail> {
        vibeface_protocol::tickets::validate_ticket_id(ticket_id).map_err(anyhow::Error::msg)?;
        let value = self
            .rpc("ticket_get", json!({ "ticket_id": ticket_id }))
            .await?;
        serde_json::from_value(value).context("invalid ticket_get response")
    }

    pub async fn ticket_cancel(
        &self,
        ticket_id: &str,
        reason: Option<&str>,
    ) -> Result<TicketDetail> {
        vibeface_protocol::tickets::validate_ticket_id(ticket_id).map_err(anyhow::Error::msg)?;
        let mut params = json!({ "ticket_id": ticket_id });
        if let Some(r) = reason {
            params["reason"] = json!(r);
        }
        let value = self.rpc("ticket_cancel", params).await?;
        serde_json::from_value(value).context(vibeface_protocol::OutcomeUnknown(
            "invalid ticket_cancel response; check the original ticket".into(),
        ))
    }

    pub async fn ticket_logs(
        &self,
        ticket_id: &str,
        offset: Option<u64>,
        limit: Option<usize>,
        tail: bool,
    ) -> Result<TicketLogsResponse> {
        vibeface_protocol::tickets::validate_ticket_id(ticket_id).map_err(anyhow::Error::msg)?;
        let mut params = json!({ "ticket_id": ticket_id, "tail": tail });
        if let Some(o) = offset {
            params["offset"] = json!(o);
        }
        if let Some(l) = limit {
            params["limit"] = json!(l);
        }
        let value = self.rpc("ticket_logs", params).await?;
        serde_json::from_value(value).context("invalid ticket_logs response")
    }

    pub async fn node_chat(&self, req: NodeChatRequest) -> Result<NodeChatResponse> {
        ensure!(
            !req.messages.is_empty(),
            "node_chat requires at least one message"
        );
        let params = serde_json::to_value(req)?;
        let value = self.rpc("node_chat", params).await?;
        serde_json::from_value(value).context("invalid node_chat response")
    }

    pub async fn write_state(&self) -> Result<Value> {
        self.connection.call("write_state", json!({})).await
    }

    pub async fn diagnostics(&self) -> Result<Value> {
        self.connection.call("diagnostics", json!({})).await
    }

    pub async fn relay_settings(&self) -> Result<Value> {
        self.connection.call("relay_settings", json!({})).await
    }

    pub async fn configure_relay(&self, params: Value) -> Result<Value> {
        self.connection.call("configure_relay", params).await
    }

    pub async fn share_link(&self) -> Result<String> {
        let value = self.connection.call("share_link", json!({})).await?;
        value["link"]
            .as_str()
            .map(str::to_owned)
            .context("share_link missing link")
    }

    pub async fn mcp_tokens(&self) -> Result<Value> {
        self.connection.call("mcp_tokens", json!({})).await
    }

    pub async fn create_mcp_token(&self, label: &str) -> Result<Value> {
        self.connection
            .call("create_mcp_token", json!({ "label": label }))
            .await
    }

    pub async fn revoke_mcp_token(&self, token_id: &str) -> Result<Value> {
        self.connection
            .call("revoke_mcp_token", json!({ "token_id": token_id }))
            .await
    }

    pub async fn create_mcp_approval_code(&self) -> Result<Value> {
        self.connection
            .call("create_mcp_approval_code", json!({}))
            .await
    }

    pub async fn node_invite(&self) -> Result<Value> {
        self.connection.call("node_invite", json!({})).await
    }

    pub async fn node_join_requests(&self) -> Result<Value> {
        self.connection.call("node_join_requests", json!({})).await
    }

    pub async fn pending_joins(&self) -> Result<Value> {
        self.connection.call("join_status", json!({})).await
    }

    pub async fn approve_join(&self, params: Value) -> Result<Value> {
        self.connection.call("approve", params).await
    }

    pub async fn entrances(&self) -> Result<Value> {
        self.connection.call("entrances", json!({})).await
    }

    pub async fn logs(&self, filter: Value) -> Result<Value> {
        self.connection.call("logs", filter).await
    }

    pub async fn delivery(&self, request: Value) -> Result<Value> {
        self.connection.call("delivery", request).await
    }
}
