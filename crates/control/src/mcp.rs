//! Canonical MCP tool definitions shared by Core Streamable HTTP `/mcp` and CLI stdio `vibeface mcp`.
use serde_json::{Value, json};

pub const PROTOCOL_VERSION: &str = "2025-11-25";

#[derive(Debug, Clone, Copy)]
pub struct ToolDef {
    pub name: &'static str,
    pub description: &'static str,
    pub read_only: bool,
}

pub const TOOLS: &[ToolDef] = &[
    ToolDef {
        name: "vibeface_nodes",
        description: "List personal network nodes, online state, and enabled execution providers.",
        read_only: true,
    },
    ToolDef {
        name: "vibeface_node_settings",
        description: "Read non-secret settings, allowed roots, and provider status for this or a remote Node.",
        read_only: true,
    },
    ToolDef {
        name: "vibeface_configure_node",
        description: "Update allowed workspace roots on this or a remote Node.",
        read_only: false,
    },
    ToolDef {
        name: "vibeface_configure_provider",
        description: "Configure execution toggle, default model, binary path, or write-only env vars for a provider on this or a remote Node.",
        read_only: false,
    },
    ToolDef {
        name: "vibeface_probe_providers",
        description: "Probe one or all AI providers (availability, login status, models) on this or a remote Node.",
        read_only: true,
    },
    ToolDef {
        name: "vibeface_ticket_create",
        description: "Create and dispatch a standalone ticket to a local or remote Node's execution agent. Recorded in the linear per-author signed log; process output stays local on the executing Node.",
        read_only: false,
    },
    ToolDef {
        name: "vibeface_ticket_list",
        description: "List tickets synced across the personal network.",
        read_only: true,
    },
    ToolDef {
        name: "vibeface_ticket_get",
        description: "Read full details and final result of one ticket.",
        read_only: true,
    },
    ToolDef {
        name: "vibeface_ticket_cancel",
        description: "Cancel a running or open ticket on its executing Node.",
        read_only: false,
    },
    ToolDef {
        name: "vibeface_ticket_logs",
        description: "Pull redacted execution output logs on demand from the Node executing the ticket.",
        read_only: true,
    },
    ToolDef {
        name: "vibeface_node_chat",
        description: "Send a stateless single-turn chat request to a Node's logged-in agent without persisting chat history in the shared log.",
        read_only: false,
    },
    ToolDef {
        name: "vibeface_read_logs",
        description: "Read filtered Node operational logs.",
        read_only: true,
    },
    ToolDef {
        name: "vibeface_create_invite",
        description: "Create a single-use, 10-minute invite link for a new device to request joining the personal network (still requires human 6-digit approval).",
        read_only: false,
    },
    ToolDef {
        name: "vibeface_join_requests",
        description: "List metadata-only pending device join requests waiting for human 6-digit approval.",
        read_only: true,
    },
];

pub fn is_http_supported(_name: &str) -> bool {
    true
}

pub fn input_schema(name: &str) -> Value {
    match name {
        "vibeface_nodes" => json!({
            "type": "object",
            "properties": {
                "check_connections": { "type": "boolean", "description": "Actively probe peer connections." }
            },
            "additionalProperties": false
        }),
        "vibeface_node_settings" => json!({
            "type": "object",
            "properties": {
                "target_node": { "type": "string", "description": "Target Node device ID. Defaults to this Node." }
            },
            "additionalProperties": false
        }),
        "vibeface_configure_node" => json!({
            "type": "object",
            "required": ["roots"],
            "properties": {
                "target_node": { "type": "string", "description": "Target Node device ID. Defaults to this Node." },
                "roots": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Allowed absolute project root directories."
                }
            },
            "additionalProperties": false
        }),
        "vibeface_configure_provider" => json!({
            "type": "object",
            "required": ["provider"],
            "properties": {
                "target_node": { "type": "string", "description": "Target Node device ID. Defaults to this Node." },
                "provider": {
                    "type": "string",
                    "enum": ["codex", "claude", "cursor", "pi", "opencode", "antigravity"]
                },
                "execution": { "type": "boolean", "description": "Enable or disable ticket execution on this provider." },
                "execution_model": { "type": ["string", "null"], "description": "Default model for ticket execution." },
                "bin": { "type": ["string", "null"], "description": "Explicit executable path." },
                "connect_local": { "type": "boolean", "description": "Auto-discover local CLI login and binary." },
                "env": {
                    "type": "object",
                    "description": "Write-only environment variables (string to set, null to delete; values are never read back).",
                    "additionalProperties": { "type": ["string", "null"] }
                }
            },
            "additionalProperties": false
        }),
        "vibeface_probe_providers" => json!({
            "type": "object",
            "properties": {
                "target_node": { "type": "string", "description": "Target Node device ID. Defaults to this Node." },
                "provider": {
                    "type": "string",
                    "enum": ["codex", "claude", "cursor", "pi", "opencode", "antigravity"]
                }
            },
            "additionalProperties": false
        }),
        "vibeface_ticket_create" => json!({
            "type": "object",
            "required": ["title", "prompt", "cwd"],
            "properties": {
                "title": { "type": "string", "maxLength": 160 },
                "prompt": { "type": "string" },
                "cwd": { "type": "string", "description": "Absolute directory inside the target Node's allowed roots." },
                "target_node": { "type": "string", "description": "Target Node device ID. Defaults to this Node." },
                "agent": {
                    "type": "string",
                    "enum": ["codex", "claude", "antigravity"],
                    "description": "Supported one-shot execution agent."
                },
                "model": { "type": "string" },
                "effort": { "type": "string" },
                "isolation": { "type": "string", "enum": ["worktree"] },
                "call_ref": { "type": "string", "description": "Optional idempotency key unique per target Node." }
            },
            "additionalProperties": false
        }),
        "vibeface_ticket_list" => json!({
            "type": "object",
            "properties": {
                "state": { "type": "string", "enum": ["open", "finished", "cancelled"] },
                "target_node": { "type": "string" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 500 }
            },
            "additionalProperties": false
        }),
        "vibeface_ticket_get" => json!({
            "type": "object",
            "required": ["ticket_id"],
            "properties": {
                "ticket_id": { "type": "string" }
            },
            "additionalProperties": false
        }),
        "vibeface_ticket_cancel" => json!({
            "type": "object",
            "required": ["ticket_id"],
            "properties": {
                "ticket_id": { "type": "string" },
                "reason": { "type": "string" }
            },
            "additionalProperties": false
        }),
        "vibeface_ticket_logs" => json!({
            "type": "object",
            "required": ["ticket_id"],
            "properties": {
                "ticket_id": { "type": "string" },
                "offset": { "type": "integer", "minimum": 0 },
                "limit": { "type": "integer", "minimum": 1, "maximum": 262144 },
                "tail": { "type": "boolean" }
            },
            "additionalProperties": false
        }),
        "vibeface_node_chat" => json!({
            "type": "object",
            "required": ["messages"],
            "properties": {
                "target_node": { "type": "string", "description": "Target Node device ID. Defaults to this Node." },
                "agent": {
                    "type": "string",
                    "enum": ["codex", "claude", "antigravity"],
                    "description": "Supported one-shot execution agent."
                },
                "model": { "type": "string" },
                "cwd": { "type": "string" },
                "system_prompt": { "type": "string" },
                "include_recent_tickets": { "type": "boolean" },
                "messages": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 64,
                    "items": {
                        "type": "object",
                        "required": ["role", "content"],
                        "properties": {
                            "role": { "type": "string", "enum": ["system", "user", "assistant"] },
                            "content": { "type": "string" }
                        },
                        "additionalProperties": false
                    }
                }
            },
            "additionalProperties": false
        }),
        "vibeface_read_logs" => json!({
            "type": "object",
            "properties": {
                "level": { "type": "string", "description": "Minimum log level filter (e.g. warn, error, info)." },
                "contains": { "type": "string", "description": "Substring filter." },
                "limit": { "type": "integer", "minimum": 1, "maximum": 500 }
            },
            "additionalProperties": false
        }),
        "vibeface_create_invite" | "vibeface_join_requests" => json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
        _ => json!({"type": "object", "properties": {}, "additionalProperties": false}),
    }
}

pub fn tools_list_value() -> Value {
    tools_list_filtered(|_| true)
}

pub fn http_tools_list_value() -> Value {
    tools_list_filtered(is_http_supported)
}

fn tools_list_filtered(include: impl Fn(&str) -> bool) -> Value {
    let tools: Vec<Value> = TOOLS
        .iter()
        .filter(|tool| include(tool.name))
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": input_schema(tool.name),
                "annotations": {
                    "readOnlyHint": tool.read_only
                }
            })
        })
        .collect();
    json!({ "tools": tools })
}

pub fn tool_result_ok(value: &Value) -> Value {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": value,
        "isError": false
    })
}

pub fn tool_result_err(message: impl std::fmt::Display) -> Value {
    json!({
        "content": [{ "type": "text", "text": message.to_string() }],
        "isError": true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_contains_all_fourteen_unique_tools() {
        assert_eq!(TOOLS.len(), 14);
        let mut names = std::collections::BTreeSet::new();
        for tool in TOOLS {
            assert!(names.insert(tool.name), "duplicate tool {}", tool.name);
            let schema = input_schema(tool.name);
            assert_eq!(schema["type"], "object", "{}", tool.name);
            assert_eq!(schema["additionalProperties"], false, "{}", tool.name);
        }
        assert_eq!(tools_list_value()["tools"].as_array().unwrap().len(), 14);
        assert_eq!(
            http_tools_list_value()["tools"].as_array().unwrap().len(),
            14
        );
    }

    #[test]
    fn ticket_create_schema_requires_no_conversation_id() {
        let schema = input_schema("vibeface_ticket_create");
        assert_eq!(schema["required"], json!(["title", "prompt", "cwd"]));
        assert!(schema["properties"].get("conversation_id").is_none());
        assert_eq!(
            schema["properties"]["agent"]["enum"],
            json!(["codex", "claude", "antigravity"])
        );
    }
}
