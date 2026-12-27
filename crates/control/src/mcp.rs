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
    ToolDef {
        name: "vibeface_create_invite",
        description: "Create a single-use, 10-minute invite link for a new device to request joining the personal network (still requires human 6-digit manager approval). Uses the Node's own bounded invite quota on HTTP /mcp and the manager client key on CLI stdio.",
        read_only: false,
    },
    ToolDef {
        name: "vibeface_join_requests",
        description: "List metadata-only pending device join requests waiting for human 6-digit manager approval (omits SAS nonces, commitments, and short codes). HTTP /mcp lists requests held by this Node; CLI stdio lists requests visible through the manager client.",
        read_only: true,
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
        "vibeface_list_bots"
        | "vibeface_open_works"
        | "vibeface_questions"
        | "vibeface_create_invite"
        | "vibeface_join_requests" => json!({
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_contains_all_sixteen_unique_tools() {
        assert_eq!(TOOLS.len(), 16);
        let mut names = std::collections::BTreeSet::new();
        for tool in TOOLS {
            assert!(names.insert(tool.name), "duplicate tool {}", tool.name);
            let schema = input_schema(tool.name);
            assert_eq!(schema["type"], "object", "{}", tool.name);
            assert_eq!(schema["additionalProperties"], false, "{}", tool.name);
        }
        let listed = tools_list_value();
        assert_eq!(listed["tools"].as_array().unwrap().len(), 16);
        let http_listed = http_tools_list_value();
        assert_eq!(http_listed["tools"].as_array().unwrap().len(), 14);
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
}
