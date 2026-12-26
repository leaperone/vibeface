//! Canonical MCP tool definitions shared by Core Streamable HTTP `/mcp` and CLI stdio `vibeface mcp`.
use serde_json::{Value, json};

pub const PROTOCOL_VERSION: &str = "2025-11-25";
pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;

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
        name: "vibeface_list_bots",
        description: "List Bots and the primary Bot in the personal network.",
        read_only: true,
    },
    ToolDef {
        name: "vibeface_workspace_state",
        description: "Read workspace tasks, channels, and deferred inputs.",
        read_only: true,
    },
    ToolDef {
        name: "vibeface_open_works",
        description: "List open works across conversations.",
        read_only: true,
    },
    ToolDef {
        name: "vibeface_work_status",
        description: "Read details, progress, and result of one work.",
        read_only: true,
    },
    ToolDef {
        name: "vibeface_conversation_history",
        description: "Read paged conversation history (messages, works, or schedules).",
        read_only: true,
    },
    ToolDef {
        name: "vibeface_questions",
        description: "List unanswered questions waiting for input.",
        read_only: true,
    },
    ToolDef {
        name: "vibeface_read_logs",
        description: "Read filtered Node logs.",
        read_only: true,
    },
    ToolDef {
        name: "vibeface_send_input",
        description: "Send a message or instruction to a Bot or workspace task scope.",
        read_only: false,
    },
    ToolDef {
        name: "vibeface_workspace_command",
        description: "Create, revise, assign, or control workspace tasks and channels.",
        read_only: false,
    },
    ToolDef {
        name: "vibeface_answer_question",
        description: "Answer a pending question.",
        read_only: false,
    },
    ToolDef {
        name: "vibeface_stop_reply",
        description: "Cancel an active Bot reply.",
        read_only: false,
    },
    ToolDef {
        name: "vibeface_dispatch_work",
        description: "Directly dispatch work to a local or remote Node's enabled local execution agent (codex, claude, cursor, pi, opencode, antigravity) with call_ref idempotency, roots enforcement, and shared DAG recording.",
        read_only: false,
    },
    ToolDef {
        name: "vibeface_stop_work",
        description: "Interrupt a running work.",
        read_only: false,
    },
];

pub fn is_http_supported(name: &str) -> bool {
    !matches!(name, "vibeface_send_input" | "vibeface_workspace_command")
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
        "vibeface_list_bots" | "vibeface_open_works" | "vibeface_questions" => json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
        "vibeface_workspace_state" => json!({
            "type": "object",
            "properties": {
                "channel_id": { "type": "string" },
                "task_id": { "type": "string" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 500 }
            },
            "additionalProperties": false
        }),
        "vibeface_work_status" => json!({
            "type": "object",
            "required": ["conversation_id", "work_id"],
            "properties": {
                "conversation_id": { "type": "string" },
                "work_id": { "type": "string" }
            },
            "additionalProperties": false
        }),
        "vibeface_conversation_history" => json!({
            "type": "object",
            "required": ["conversation_id", "section"],
            "properties": {
                "conversation_id": { "type": "string" },
                "section": {
                    "type": "string",
                    "enum": [
                        "messages",
                        "works",
                        "schedules",
                        "owner_jobs",
                        "owner_scope_jobs",
                        "owner_memory_conflicts"
                    ]
                },
                "cursor": { "type": "string" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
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
        "vibeface_send_input" => json!({
            "type": "object",
            "required": ["conversation_id", "text"],
            "properties": {
                "conversation_id": { "type": "string" },
                "text": { "type": "string" },
                "message_id": { "type": "string", "description": "Optional idempotency ID." },
                "target": {
                    "type": "object",
                    "description": "Optional workspace input target (e.g. task, channel, or work)."
                }
            },
            "additionalProperties": false
        }),
        "vibeface_workspace_command" => json!({
            "type": "object",
            "required": ["command"],
            "properties": {
                "command_id": { "type": "string", "description": "Optional idempotency ID." },
                "command": {
                    "type": "object",
                    "description": "WorkspaceCommand payload tagged with kind."
                }
            },
            "additionalProperties": false
        }),
        "vibeface_answer_question" => json!({
            "type": "object",
            "required": ["question_id", "text"],
            "properties": {
                "conversation_id": { "type": "string", "description": "Optional conversation ID for direct routing." },
                "question_id": { "type": "string" },
                "text": { "type": "string" }
            },
            "additionalProperties": false
        }),
        "vibeface_stop_reply" => json!({
            "type": "object",
            "required": ["conversation_id", "trigger"],
            "properties": {
                "conversation_id": { "type": "string" },
                "trigger": { "type": "string" }
            },
            "additionalProperties": false
        }),
        "vibeface_dispatch_work" => json!({
            "type": "object",
            "required": ["conversation_id", "call_ref", "title", "prompt"],
            "properties": {
                "conversation_id": { "type": "string" },
                "call_ref": { "type": "string", "description": "Idempotency reference unique within this conversation." },
                "title": { "type": "string", "maxLength": 120 },
                "prompt": { "type": "string" },
                "target_node": { "type": "string", "description": "Target Node device ID. Defaults to this Node." },
                "agent": {
                    "type": "string",
                    "enum": ["codex", "claude", "cursor", "pi", "opencode", "antigravity"]
                },
                "cwd": { "type": "string", "description": "Absolute directory inside the target Node's allowed roots." },
                "model": { "type": "string" },
                "effort": { "type": "string" },
                "continues": { "type": "string", "description": "Existing work ID to continue." },
                "thread": { "type": "string", "description": "Existing provider session/thread ID." },
                "isolation": { "type": "string", "enum": ["worktree"] }
            },
            "additionalProperties": false
        }),
        "vibeface_stop_work" => json!({
            "type": "object",
            "required": ["conversation_id", "work_id"],
            "properties": {
                "conversation_id": { "type": "string" },
                "work_id": { "type": "string" }
            },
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

pub fn rpc_result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub fn rpc_error(id: Value, code: i64, message: impl std::fmt::Display) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message.to_string() }
    })
}

pub fn parse_error(message: impl std::fmt::Display) -> Value {
    rpc_error(Value::Null, PARSE_ERROR, message)
}

pub fn invalid_request(id: Value) -> Value {
    rpc_error(id, INVALID_REQUEST, "Invalid Request")
}

pub fn method_not_found(id: Value, method: &str) -> Value {
    rpc_error(id, METHOD_NOT_FOUND, format!("Method not found: {method}"))
}

pub fn initialize_result(version: &str) -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {
            "tools": { "listChanged": false }
        },
        "serverInfo": {
            "name": "vibeface",
            "version": version,
        }
    })
}

pub fn ping_result() -> Value {
    json!({})
}

pub fn tool_call_args(params: &Value) -> (String, Value) {
    let name = params["name"].as_str().unwrap_or_default().to_owned();
    let args = if params["arguments"].is_object() {
        params["arguments"].clone()
    } else {
        json!({})
    };
    (name, args)
}

/// Streamable HTTP `/mcp` and CLI stdio classification. A missing `id` is a notification.
/// The internal Cursor callback MCP is stricter and is not classified here.
#[derive(Debug)]
pub enum JsonRpc {
    Notification,
    Request {
        id: Value,
        method: String,
        params: Value,
    },
}

pub fn classify_jsonrpc(request: &Value) -> Result<JsonRpc, Value> {
    let Some(obj) = request.as_object() else {
        return Err(invalid_request(Value::Null));
    };
    let jsonrpc_ok = obj.get("jsonrpc").and_then(Value::as_str) == Some("2.0");
    let method = obj.get("method").and_then(Value::as_str);
    let raw_id = obj.get("id");
    let valid_id = raw_id.is_none_or(|id| id.is_string() || id.is_number());
    if !jsonrpc_ok || method.is_none() || !valid_id {
        let reply_id = raw_id
            .filter(|id| id.is_string() || id.is_number())
            .cloned()
            .unwrap_or(Value::Null);
        return Err(invalid_request(reply_id));
    }
    let method = method.unwrap_or_default();
    if method.starts_with("notifications/") || raw_id.is_none() {
        return Ok(JsonRpc::Notification);
    }
    Ok(JsonRpc::Request {
        id: raw_id.cloned().unwrap_or(Value::Null),
        method: method.to_owned(),
        params: obj.get("params").cloned().unwrap_or(Value::Null),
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
        let listed = tools_list_value();
        assert_eq!(listed["tools"].as_array().unwrap().len(), 14);
        let http_listed = http_tools_list_value();
        assert_eq!(http_listed["tools"].as_array().unwrap().len(), 12);
    }

    #[test]
    fn dispatch_work_schema_lists_all_six_providers() {
        let schema = input_schema("vibeface_dispatch_work");
        assert_eq!(
            schema["properties"]["agent"]["enum"],
            json!(["codex", "claude", "cursor", "pi", "opencode", "antigravity"])
        );
        assert_eq!(
            schema["required"],
            json!(["conversation_id", "call_ref", "title", "prompt"])
        );
    }

    #[test]
    fn classify_rejects_invalid_jsonrpc_objects() {
        let err = classify_jsonrpc(&json!({})).unwrap_err();
        assert_eq!(err["error"]["code"], INVALID_REQUEST);
        assert_eq!(err["id"], Value::Null);
        let err =
            classify_jsonrpc(&json!({"jsonrpc": "1.0", "id": 1, "method": "ping"})).unwrap_err();
        assert_eq!(err["error"]["code"], INVALID_REQUEST);
        assert_eq!(err["id"], 1);
    }

    #[test]
    fn classify_treats_missing_id_as_notification() {
        let kind = classify_jsonrpc(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .unwrap();
        assert!(matches!(kind, JsonRpc::Notification));
        let kind = classify_jsonrpc(&json!({
            "jsonrpc": "2.0",
            "method": "ping"
        }))
        .unwrap();
        assert!(matches!(kind, JsonRpc::Notification));
    }

    #[test]
    fn initialize_result_uses_shared_protocol_version() {
        let result = initialize_result("0.0.1");
        assert_eq!(result["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(result["serverInfo"]["name"], "vibeface");
        assert_eq!(result["serverInfo"]["version"], "0.0.1");
    }

    #[test]
    fn tool_call_args_default_to_empty_object() {
        let (name, args) = tool_call_args(&json!({"name": "vibeface_nodes"}));
        assert_eq!(name, "vibeface_nodes");
        assert_eq!(args, json!({}));
        let (name, args) = tool_call_args(&json!({
            "name": "vibeface_read_logs",
            "arguments": { "limit": 5 }
        }));
        assert_eq!(name, "vibeface_read_logs");
        assert_eq!(args["limit"], 5);
    }
}
