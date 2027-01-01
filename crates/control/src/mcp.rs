//! Canonical MCP tool definitions shared by Core Streamable HTTP `/mcp` and CLI stdio `vibeface mcp`.
use anyhow::{Context as _, Result, ensure};
use serde_json::{Value, json};
use vibeface_protocol::bots::{
    BotCreateRequest, BotDecideRequest, BotGetRequest, BotListRequest, BotSendRequest,
    BotUpdateRequest,
};

pub const PROTOCOL_VERSION: &str = "2025-11-25";
pub const MAX_BOT_GET_LIMIT: usize = 500;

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
        description: "List synced tickets. To reconcile an uncertain write, supply its original target_node and call_ref without a state filter.",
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
        name: "vibeface_bot_list",
        description: "List persistent Bots by stable ID. Pass next_after as after until the response has no next_after.",
        read_only: true,
    },
    ToolDef {
        name: "vibeface_bot_create",
        description: "Create a persistent named bot in the personal network using a caller-generated stable call_ref. Never accepts secrets or API keys.",
        read_only: false,
    },
    ToolDef {
        name: "vibeface_bot_update",
        description: "Replace a persistent bot's profile fields using optimistic revision comparison and a caller-generated stable call_ref.",
        read_only: false,
    },
    ToolDef {
        name: "vibeface_bot_get",
        description: "Read a bot profile and paginated thread messages (oldest to newest) without starting work.",
        read_only: true,
    },
    ToolDef {
        name: "vibeface_bot_send",
        description: "Append a user message to a bot thread with a stable call_ref (chat or ticket intent). Never dispatches a ticket directly; re-read with vibeface_bot_get for replies.",
        read_only: false,
    },
    ToolDef {
        name: "vibeface_bot_decide",
        description: "Approve (dispatch with reviewed draft) or dismiss (without draft) a pending bot ticket proposal using a stable call_ref.",
        read_only: false,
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
                "call_ref": { "type": "string", "description": "Optional idempotency key unique per target Node." }
            },
            "additionalProperties": false
        }),
        "vibeface_ticket_list" => json!({
            "type": "object",
            "properties": {
                "state": { "type": "string", "enum": ["open", "finished", "cancelled"] },
                "target_node": { "type": "string" },
                "call_ref": { "type": "string", "description": "Check this request on its original target_node across all states." },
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
        "vibeface_bot_list" => json!({
            "type": "object",
            "properties": {
                "after": { "type": "string", "minLength": 1, "maxLength": 128, "description": "The previous page's next_after cursor." }
            },
            "additionalProperties": false
        }),
        "vibeface_bot_create" => json!({
            "type": "object",
            "required": ["call_ref", "name"],
            "properties": {
                "call_ref": { "type": "string", "description": "Caller-generated stable protocol ID (e.g. UUID) for idempotency." },
                "name": { "type": "string", "minLength": 1, "description": "Bot display name." },
                "instructions": { "type": "string", "description": "Persistent instructions for the bot." },
                "memory": { "type": "string", "description": "Persistent non-secret memory for the bot." },
                "project": { "type": "string", "description": "Descriptive project context." },
                "agent": {
                    "type": "string",
                    "enum": ["codex", "claude", "antigravity"],
                    "description": "Explicit one-shot chat provider and default task agent (defaults to codex)."
                },
                "model": { "type": ["string", "null"], "description": "Optional default model; omit when unset." },
                "target_node": { "type": ["string", "null"], "description": "Optional default target Node device ID; omit when unset." },
                "cwd": { "type": "string", "description": "Default working directory for ticket drafts." }
            },
            "additionalProperties": false
        }),
        "vibeface_bot_update" => json!({
            "type": "object",
            "required": [
                "bot_id",
                "revision",
                "call_ref",
                "name",
                "instructions",
                "memory",
                "project",
                "agent",
                "cwd"
            ],
            "properties": {
                "bot_id": { "type": "string" },
                "revision": { "type": "string", "description": "Expected current bot revision for compare-and-replace." },
                "call_ref": { "type": "string", "description": "Caller-generated stable protocol ID (e.g. UUID) for idempotency." },
                "name": { "type": "string", "minLength": 1 },
                "instructions": { "type": "string" },
                "memory": { "type": "string" },
                "project": { "type": "string" },
                "agent": {
                    "type": "string",
                    "enum": ["codex", "claude", "antigravity"]
                },
                "model": { "type": ["string", "null"] },
                "target_node": { "type": ["string", "null"] },
                "cwd": { "type": "string" }
            },
            "additionalProperties": false
        }),
        "vibeface_bot_get" => json!({
            "type": "object",
            "required": ["bot_id"],
            "properties": {
                "bot_id": { "type": "string" },
                "before": { "type": "string", "description": "Opaque pagination token to load earlier messages." },
                "limit": { "type": "integer", "minimum": 1, "maximum": MAX_BOT_GET_LIMIT }
            },
            "additionalProperties": false
        }),
        "vibeface_bot_send" => json!({
            "type": "object",
            "required": ["bot_id", "content", "call_ref"],
            "properties": {
                "bot_id": { "type": "string" },
                "content": { "type": "string", "minLength": 1 },
                "call_ref": { "type": "string", "description": "Caller-generated stable protocol ID (e.g. UUID) for idempotency." },
                "intent": {
                    "type": "string",
                    "enum": ["chat", "ticket"],
                    "description": "Message intent: 'chat' (default) or 'ticket' (guarantees a reviewable draft)."
                }
            },
            "additionalProperties": false
        }),
        "vibeface_bot_decide" => json!({
            "type": "object",
            "required": ["bot_id", "proposal_id", "call_ref", "decision"],
            "properties": {
                "bot_id": { "type": "string" },
                "proposal_id": { "type": "string" },
                "call_ref": { "type": "string", "description": "Caller-generated stable protocol ID (e.g. UUID) for idempotency." },
                "decision": {
                    "type": "string",
                    "enum": ["dispatch", "dismiss"]
                },
                "draft": {
                    "type": "object",
                    "description": "Reviewed ticket draft; required for 'dispatch' and omitted for 'dismiss'.",
                    "required": ["title", "prompt", "cwd", "agent", "target_node"],
                    "properties": {
                        "title": { "type": "string", "minLength": 1, "maxLength": 160 },
                        "prompt": { "type": "string", "minLength": 1 },
                        "cwd": { "type": "string", "minLength": 1 },
                        "target_node": { "type": "string", "minLength": 1 },
                        "agent": {
                            "type": "string",
                            "enum": ["codex", "claude", "antigravity"]
                        },
                        "model": { "type": ["string", "null"] }
                    },
                    "additionalProperties": false
                }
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

pub fn validate_bot_tool_call(name: &str, args: Value) -> Result<(&'static str, Value)> {
    ensure!(
        args.is_object(),
        "arguments for {name} must be a JSON object"
    );
    match name {
        "vibeface_bot_list" => {
            let req: BotListRequest =
                serde_json::from_value(args).context("invalid vibeface_bot_list arguments")?;
            req.validate().map_err(anyhow::Error::msg)?;
            Ok(("bot_list", serde_json::to_value(req)?))
        }
        "vibeface_bot_create" => {
            let req: BotCreateRequest =
                serde_json::from_value(args).context("invalid vibeface_bot_create arguments")?;
            req.validate().map_err(anyhow::Error::msg)?;
            Ok(("bot_create", serde_json::to_value(req)?))
        }
        "vibeface_bot_update" => {
            let req: BotUpdateRequest =
                serde_json::from_value(args).context("invalid vibeface_bot_update arguments")?;
            req.validate().map_err(anyhow::Error::msg)?;
            Ok(("bot_update", serde_json::to_value(req)?))
        }
        "vibeface_bot_get" => {
            let req: BotGetRequest =
                serde_json::from_value(args).context("invalid vibeface_bot_get arguments")?;
            req.validate().map_err(anyhow::Error::msg)?;
            ensure!(
                req.limit.is_none_or(|limit| limit <= MAX_BOT_GET_LIMIT),
                "limit must be at most {MAX_BOT_GET_LIMIT}"
            );
            Ok(("bot_get", serde_json::to_value(req)?))
        }
        "vibeface_bot_send" => {
            let req: BotSendRequest =
                serde_json::from_value(args).context("invalid vibeface_bot_send arguments")?;
            req.validate().map_err(anyhow::Error::msg)?;
            anyhow::ensure!(req.work.is_none(), "use bot_decide for a reviewed proposal");
            Ok(("bot_send", serde_json::to_value(req)?))
        }
        "vibeface_bot_decide" => {
            let req: BotDecideRequest =
                serde_json::from_value(args).context("invalid vibeface_bot_decide arguments")?;
            req.validate().map_err(anyhow::Error::msg)?;
            Ok(("bot_decide", serde_json::to_value(req)?))
        }
        _ => anyhow::bail!("unknown bot MCP tool: {name}"),
    }
}

pub fn tool_result_ok(value: &Value) -> Value {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": value,
        "isError": false
    })
}

/// Expose the same uncertainty signal over local stdio and authenticated HTTP.
pub fn tool_call_error(error: &anyhow::Error, safe_message: impl std::fmt::Display) -> Value {
    if error.is::<vibeface_protocol::OutcomeUnknown>() {
        let mut result =
            tool_result_err("Outcome unknown. Check the original receipt before retrying.");
        result["structuredContent"] = json!({
            "ok": false,
            "error": { "code": vibeface_protocol::OutcomeUnknown::CODE }
        });
        return result;
    }
    tool_result_err(safe_message)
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
    fn tool_errors_distinguish_missing_receipts_without_echoing_transport_details() {
        let error: anyhow::Error =
            vibeface_protocol::OutcomeUnknown("private detail".into()).into();
        let result = tool_call_error(&error, "private detail");
        assert_eq!(result["isError"], true);
        assert_eq!(
            result["structuredContent"]["error"]["code"],
            "outcome_unknown"
        );
        assert!(!result.to_string().contains("private detail"));
        let refused = tool_call_error(&anyhow::anyhow!("invalid"), "invalid");
        assert!(refused["structuredContent"].is_null());
    }

    #[test]
    fn catalog_contains_all_twenty_unique_tools() {
        assert_eq!(TOOLS.len(), 20);
        let mut names = std::collections::BTreeSet::new();
        for tool in TOOLS {
            assert!(names.insert(tool.name), "duplicate tool {}", tool.name);
            let schema = input_schema(tool.name);
            assert_eq!(schema["type"], "object", "{}", tool.name);
            assert_eq!(schema["additionalProperties"], false, "{}", tool.name);
        }
        assert_eq!(tools_list_value()["tools"].as_array().unwrap().len(), 20);
        assert_eq!(
            http_tools_list_value()["tools"].as_array().unwrap().len(),
            20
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

    #[test]
    fn bot_tool_schemas_enforce_strict_fields_and_no_secrets() {
        let bot_tools = [
            ("vibeface_bot_list", true),
            ("vibeface_bot_create", false),
            ("vibeface_bot_update", false),
            ("vibeface_bot_get", true),
            ("vibeface_bot_send", false),
            ("vibeface_bot_decide", false),
        ];
        for (name, read_only) in bot_tools {
            let def = TOOLS.iter().find(|tool| tool.name == name).unwrap();
            assert_eq!(def.read_only, read_only, "{name}");
            let schema = input_schema(name);
            assert_eq!(schema["additionalProperties"], false, "{name}");
            let props = schema["properties"].as_object().unwrap();
            for secret in [
                "api_key",
                "token",
                "secret",
                "env",
                "credentials",
                "password",
            ] {
                assert!(!props.contains_key(secret), "{name} exposed {secret}");
            }
        }
        let decide_draft = &input_schema("vibeface_bot_decide")["properties"]["draft"];
        assert_eq!(decide_draft["additionalProperties"], false);
        assert_eq!(
            decide_draft["required"],
            json!(["title", "prompt", "cwd", "agent", "target_node"])
        );
    }

    #[test]
    fn validate_bot_tool_call_enforces_schema_guards() {
        let (method, params) = validate_bot_tool_call("vibeface_bot_list", json!({})).unwrap();
        assert_eq!(method, "bot_list");
        assert_eq!(params, json!({}));
        assert!(validate_bot_tool_call("vibeface_bot_list", json!({"extra": 1})).is_err());
        assert!(validate_bot_tool_call("vibeface_bot_list", json!({"after": ""})).is_err());
        let (_, page) =
            validate_bot_tool_call("vibeface_bot_list", json!({"after":"bot-a"})).unwrap();
        assert_eq!(page, json!({"after":"bot-a"}));

        let (method, params) = validate_bot_tool_call(
            "vibeface_bot_create",
            json!({
                "call_ref": "550e8400-e29b-41d4-a716-446655440000",
                "name": "Ops",
                "model": null,
                "target_node": null
            }),
        )
        .unwrap();
        assert_eq!(method, "bot_create");
        assert_eq!(params["agent"], json!("codex"));
        assert!(params.get("model").is_none());
        assert!(params.get("target_node").is_none());
        assert!(
            validate_bot_tool_call("vibeface_bot_create", json!({"name": "Ops"})).is_err(),
            "missing call_ref must fail"
        );
        assert!(
            validate_bot_tool_call(
                "vibeface_bot_create",
                json!({"call_ref": "ref-1", "name": "Ops", "api_key": "sk-secret"})
            )
            .is_err(),
            "secret field must fail"
        );

        let (method, params) = validate_bot_tool_call(
            "vibeface_bot_decide",
            json!({
                "bot_id": "bot-1",
                "proposal_id": "prop-1",
                "call_ref": "ref-2",
                "decision": "dismiss"
            }),
        )
        .unwrap();
        assert_eq!(method, "bot_decide");
        assert!(params.get("draft").is_none());

        assert!(
            validate_bot_tool_call(
                "vibeface_bot_decide",
                json!({
                    "bot_id": "bot-1",
                    "proposal_id": "prop-1",
                    "call_ref": "ref-3",
                    "decision": "dispatch"
                }),
            )
            .is_err(),
            "dispatch without draft must fail"
        );
        assert!(
            validate_bot_tool_call(
                "vibeface_bot_decide",
                json!({
                    "bot_id": "bot-1",
                    "proposal_id": "prop-1",
                    "call_ref": "ref-4",
                    "decision": "dismiss",
                    "draft": {
                        "title": "T",
                        "prompt": "P",
                        "cwd": "/repo",
                        "agent": "codex"
                    }
                }),
            )
            .is_err(),
            "dismiss with draft must fail"
        );
        assert!(
            validate_bot_tool_call("vibeface_bot_get", json!({"bot_id": "bot-1", "limit": 501}))
                .is_err()
        );
    }
}
