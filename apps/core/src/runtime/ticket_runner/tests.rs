use super::*;

fn os_strings(args: Vec<OsString>) -> Vec<String> {
    args.into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

fn has_flag_pair(args: &[String], flag: &str, value: &str) -> bool {
    args.windows(2).any(|w| w[0] == flag && w[1] == value)
}

#[test]
fn codex_chat_argv_enforces_readonly_unprivileged_boundary() {
    let cwd = Path::new("/tmp/private-chat-cwd");
    let args = os_strings(build_codex_args(
        ExecutionPurpose::ConversationalChat,
        cwd,
        Some("gpt-5.4"),
        Some("medium"),
    ));

    assert_eq!(args.first().map(String::as_str), Some("exec"));
    assert_eq!(args.last().map(String::as_str), Some("-"));
    assert!(args.iter().any(|a| a == "--json"));
    assert!(args.iter().any(|a| a == "--skip-git-repo-check"));
    assert!(has_flag_pair(&args, "--sandbox", "read-only"));
    assert!(args.iter().any(|a| a == "--ephemeral"));
    assert!(args.iter().any(|a| a == "--ignore-user-config"));
    assert!(args.iter().any(|a| a == "--ignore-rules"));
    assert!(has_flag_pair(&args, "-c", r#"approval_policy="never""#));
    assert!(has_flag_pair(&args, "-c", r#"web_search="disabled""#));
    assert!(has_flag_pair(&args, "-c", "mcp_servers={}"));
    assert!(has_flag_pair(&args, "--disable", "shell_tool"));
    assert!(has_flag_pair(&args, "--disable", "unified_exec"));
    assert!(has_flag_pair(&args, "--disable", "hooks"));
    assert!(has_flag_pair(&args, "--disable", "plugins"));
    assert!(has_flag_pair(&args, "--disable", "apps"));
    assert!(has_flag_pair(&args, "--disable", "browser_use"));
    assert!(has_flag_pair(&args, "-C", "/tmp/private-chat-cwd"));
    assert!(has_flag_pair(&args, "-m", "gpt-5.4"));
    assert!(has_flag_pair(&args, "-c", "model_reasoning_effort=medium"));

    for forbidden in [
        "--dangerously-bypass-approvals-and-sandbox",
        "--dangerously-bypass-hook-trust",
        "--approve-for-me",
        "--trust",
        "--search",
        "workspace-write",
        "danger-full-access",
    ] {
        assert!(
            !args.iter().any(|a| a == forbidden),
            "chat argv must never contain {forbidden}: {args:?}"
        );
    }
}

#[test]
fn codex_ticket_argv_preserves_privileged_mode() {
    let cwd = Path::new("/tmp/project-workspace");
    let args = os_strings(build_codex_args(
        ExecutionPurpose::PrivilegedTicket,
        cwd,
        Some("gpt-5.4"),
        Some("high"),
    ));

    assert_eq!(
        args,
        vec![
            "exec",
            "--json",
            "--skip-git-repo-check",
            "-C",
            "/tmp/project-workspace",
            "-m",
            "gpt-5.4",
            "-c",
            "model_reasoning_effort=high",
            "--dangerously-bypass-approvals-and-sandbox",
            "-",
        ]
    );
}

#[test]
fn claude_chat_argv_enforces_no_tools_dont_ask_boundary() {
    let args = os_strings(build_claude_args(
        ExecutionPurpose::ConversationalChat,
        Some("claude-sonnet-4-5"),
    ));

    assert_eq!(
        args,
        vec![
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--tools",
            "",
            "--strict-mcp-config",
            "--setting-sources",
            "",
            "--settings",
            r#"{"disableAllHooks":true}"#,
            "--no-session-persistence",
            "--disable-slash-commands",
            "--permission-mode",
            "dontAsk",
            "--model",
            "claude-sonnet-4-5",
        ]
    );
    for forbidden in [
        "--dangerously-skip-permissions",
        "--allow-dangerously-skip-permissions",
        "bypassPermissions",
        "acceptEdits",
        "auto",
    ] {
        assert!(
            !args.iter().any(|a| a == forbidden),
            "claude chat argv must never contain {forbidden}: {args:?}"
        );
    }
}

#[test]
fn claude_ticket_argv_preserves_privileged_mode() {
    let args = os_strings(build_claude_args(
        ExecutionPurpose::PrivilegedTicket,
        Some("claude-sonnet-4-5"),
    ));

    assert_eq!(
        args,
        vec![
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--dangerously-skip-permissions",
            "--model",
            "claude-sonnet-4-5",
        ]
    );
}

#[test]
fn antigravity_chat_and_ticket_argv_boundaries() {
    let chat = os_strings(build_antigravity_args(ExecutionPurpose::ConversationalChat));
    assert_eq!(
        chat,
        vec!["acp", "--sandbox", "--include-default-customizations=false"]
    );
    assert!(!chat.iter().any(|a| a == "--dangerously-skip-permissions"));

    let ticket = os_strings(build_antigravity_args(ExecutionPurpose::PrivilegedTicket));
    assert_eq!(ticket, vec!["acp", "--dangerously-skip-permissions"]);
}

#[test]
fn untrusted_option_injection_is_rejected_without_leaking_values() {
    for bad_model in [
        "--dangerously-skip-permissions",
        "-c",
        "gpt-5\n--dangerously-bypass-approvals-and-sandbox",
        "sk-ant-1234567890abcdefghijklmnop",
    ] {
        let err = validate_cli_model(Some(bad_model)).expect_err("bad model must fail");
        let msg = err.to_string();
        assert!(
            !msg.contains(bad_model),
            "validation error must not echo rejected model: {msg}"
        );
    }

    for bad_effort in [
        "--dangerously-bypass-approvals-and-sandbox",
        "-s",
        "high\nsandbox_mode=\"danger-full-access\"",
        "high\" --search",
        "high;rm -rf /",
    ] {
        let err = validate_cli_effort(Some(bad_effort)).expect_err("bad effort must fail");
        let msg = err.to_string();
        assert!(
            !msg.contains(bad_effort),
            "validation error must not echo rejected effort: {msg}"
        );
    }

    assert_eq!(
        validate_cli_model(Some("  gpt-5.4  ")).expect("valid model"),
        Some("gpt-5.4".to_owned())
    );
    assert_eq!(
        validate_cli_effort(Some("  xhigh  ")).expect("valid effort"),
        Some("xhigh".to_owned())
    );
    assert_eq!(
        safe_cli_path(Path::new("-evil-cwd")),
        PathBuf::from("./-evil-cwd")
    );
    assert_eq!(
        safe_cli_path(Path::new("/tmp/safe-cwd")),
        PathBuf::from("/tmp/safe-cwd")
    );
}

#[test]
fn deny_acp_permission_never_selects_allow() {
    let with_reject_once = deny_acp_permission(&json!({
        "options": [
            { "kind": "allow_once", "optionId": "allow-1" },
            { "kind": "reject_once", "optionId": "reject-1" }
        ]
    }));
    assert_eq!(
        with_reject_once,
        json!({ "outcome": { "outcome": "selected", "optionId": "reject-1" } })
    );

    let with_reject_always = deny_acp_permission(&json!({
        "options": [
            { "kind": "allow_always", "optionId": "allow-all" },
            { "kind": "reject_always", "optionId": "reject-all" }
        ]
    }));
    assert_eq!(
        with_reject_always,
        json!({ "outcome": { "outcome": "selected", "optionId": "reject-all" } })
    );

    let allow_only = deny_acp_permission(&json!({
        "options": [
            { "kind": "allow_once", "optionId": "allow-1" },
            { "kind": "allow_always", "optionId": "allow-all" }
        ]
    }));
    assert_eq!(allow_only, json!({ "outcome": { "outcome": "cancelled" } }));

    let missing_options = deny_acp_permission(&json!({}));
    assert_eq!(
        missing_options,
        json!({ "outcome": { "outcome": "cancelled" } })
    );
}

#[test]
fn forbidden_tool_event_detectors_catch_chat_escape() {
    assert!(is_forbidden_codex_chat_item(
        &json!({ "type": "command_execution" })
    ));
    assert!(is_forbidden_codex_chat_item(
        &json!({ "type": "file_change" })
    ));
    assert!(is_forbidden_codex_chat_item(
        &json!({ "type": "mcp_tool_call" })
    ));
    assert!(is_forbidden_codex_chat_item(
        &json!({ "type": "web_search" })
    ));
    assert!(!is_forbidden_codex_chat_item(
        &json!({ "type": "agent_message", "text": "hello" })
    ));

    assert!(is_forbidden_claude_chat_event(&json!({
        "type": "assistant",
        "message": { "content": [{ "type": "tool_use", "name": "Bash" }] }
    })));
    assert!(is_forbidden_claude_chat_event(
        &json!({ "type": "control_request" })
    ));
    assert!(!is_forbidden_claude_chat_event(&json!({
        "type": "assistant",
        "message": { "content": [{ "type": "text", "text": "hello" }] }
    })));

    assert!(is_forbidden_acp_tool_update(&json!({
        "sessionUpdate": "tool_call",
        "status": "in_progress"
    })));
    assert!(is_forbidden_acp_tool_update(&json!({
        "sessionUpdate": "tool_call_update",
        "status": "completed"
    })));
    assert!(is_forbidden_acp_tool_update(&json!({
        "sessionUpdate": "tool_call",
        "rawOutput": "secret"
    })));
    assert!(!is_forbidden_acp_tool_update(&json!({
        "sessionUpdate": "tool_call",
        "status": "pending"
    })));
    assert!(!is_forbidden_acp_tool_update(&json!({
        "sessionUpdate": "tool_call_update",
        "status": "cancelled"
    })));
    assert!(!is_forbidden_acp_tool_update(&json!({
        "sessionUpdate": "agent_message_chunk",
        "content": { "type": "text", "text": "hi" }
    })));
}

#[cfg(unix)]
mod unix_fixtures {
    use super::*;
    use crate::store::tickets::ticket_log_path;
    use std::{fs, os::unix::fs::PermissionsExt};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Result<Self> {
            let dir = std::env::temp_dir()
                .join(format!("vf-ticket-runner-{label}-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir)?;
            Ok(Self(dir))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_executable(path: &Path, script: &str) -> Result<()> {
        fs::write(path, script)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        Ok(())
    }

    fn synthetic_ticket_id() -> String {
        format!("tkt-{}", "a".repeat(64))
    }

    #[tokio::test]
    async fn codex_chat_verifies_argv_auth_redaction_and_drops_ticket_logs() -> Result<()> {
        let root = TestDir::new("codex-chat")?;
        let cwd = root.path().join("empty-chat");
        let data_dir = root.path().join("data");
        fs::create_dir_all(&cwd)?;
        fs::create_dir_all(&data_dir)?;
        let argv_file = root.path().join("argv.json");
        let bin = root.path().join("fake-codex");
        let secret = "sk-synthetic-codex-secret-9999";

        write_executable(
            &bin,
            &format!(
                "#!/usr/bin/env python3
import json, os, sys
with open({argv_path:?}, 'w') as f:
    json.dump({{'argv': sys.argv[1:], 'auth': os.environ.get('OPENAI_API_KEY')}}, f)
prompt = sys.stdin.read()
print(json.dumps({{'type': 'item.completed', 'item': {{'type': 'agent_message', 'text': f'reply:{{prompt}} leak={secret}'}}}}), flush=True)\n",
                argv_path = argv_file.to_string_lossy(),
                secret = secret,
            ),
        )?;

        let (_tx, rx) = watch::channel(false);
        let tid = synthetic_ticket_id();
        let res = run_provider_oneshot(RunnerRequest {
            provider: Provider::Codex,
            bin,
            env: BTreeMap::from([("OPENAI_API_KEY".into(), secret.into())]),
            cwd,
            model: Some("gpt-5.4".into()),
            effort: Some("low".into()),
            prompt: "hello codex".into(),
            log_ctx: Some(TicketLogContext {
                data_dir: data_dir.clone(),
                ticket_id: tid.clone(),
                secrets: vec![secret.into()],
            }),
            cancel: rx,
            is_chat: true,
        })
        .await?;

        assert!(res.error.is_none(), "unexpected error: {:?}", res.error);
        assert!(res.text.contains("reply:hello codex"));
        assert!(!res.text.contains(secret), "secret leaked in chat reply");

        let recorded: Value = serde_json::from_str(&fs::read_to_string(&argv_file)?)?;
        assert_eq!(recorded["auth"].as_str(), Some(secret));
        let argv: Vec<String> = recorded["argv"]
            .as_array()
            .expect("argv array")
            .iter()
            .map(|v| v.as_str().expect("argv string").to_owned())
            .collect();
        assert!(has_flag_pair(&argv, "--sandbox", "read-only"));
        assert!(argv.iter().any(|a| a == "--ephemeral"));
        assert!(argv.iter().any(|a| a == "--ignore-user-config"));
        assert!(argv.iter().any(|a| a == "--ignore-rules"));
        assert!(has_flag_pair(&argv, "-c", r#"web_search="disabled""#));
        assert!(has_flag_pair(&argv, "--disable", "shell_tool"));
        assert!(has_flag_pair(&argv, "--disable", "hooks"));
        assert!(has_flag_pair(&argv, "--disable", "plugins"));
        assert!(
            !argv
                .iter()
                .any(|a| a == "--dangerously-bypass-approvals-and-sandbox")
        );

        let log_path = ticket_log_path(&data_dir, &tid)?;
        assert!(
            !log_path.exists() && !data_dir.join("ticket-logs").exists(),
            "chat must never persist ticket logs even when log_ctx is passed"
        );
        Ok(())
    }

    #[tokio::test]
    async fn codex_chat_refuses_tool_execution_event_and_ticket_mode_stays_privileged() -> Result<()>
    {
        let root = TestDir::new("codex-tool-and-ticket")?;
        let cwd = root.path().join("workspace");
        let data_dir = root.path().join("data");
        fs::create_dir_all(&cwd)?;
        fs::create_dir_all(&data_dir)?;

        let tool_bin = root.path().join("fake-codex-tool");
        write_executable(
            &tool_bin,
            "#!/usr/bin/env python3
import json, sys
_ = sys.stdin.read()
print(json.dumps({'type': 'item.started', 'item': {'type': 'command_execution', 'command': 'id'}}), flush=True)\n",
        )?;

        let (_tx, rx) = watch::channel(false);
        let chat_res = run_provider_oneshot(RunnerRequest {
            provider: Provider::Codex,
            bin: tool_bin,
            env: BTreeMap::new(),
            cwd: cwd.clone(),
            model: None,
            effort: None,
            prompt: "run id".into(),
            log_ctx: None,
            cancel: rx,
            is_chat: true,
        })
        .await?;
        assert_eq!(chat_res.failure_kind, Some(FailureKind::Rejected));
        assert!(chat_res.error.is_some());
        assert!(chat_res.text.is_empty());

        let argv_file = root.path().join("ticket-argv.json");
        let ticket_bin = root.path().join("fake-codex-ticket");
        let secret = "sk-synthetic-ticket-secret-8888";
        write_executable(
            &ticket_bin,
            &format!(
                "#!/usr/bin/env python3
import json, sys
with open({argv_path:?}, 'w') as f:
    json.dump(sys.argv[1:], f)
_ = sys.stdin.read()
print(json.dumps({{'type': 'item.completed', 'item': {{'type': 'command_execution', 'command': 'echo ok'}}}}), flush=True)
print(json.dumps({{'type': 'item.completed', 'item': {{'type': 'agent_message', 'text': 'ticket ok {secret}'}}}}), flush=True)\n",
                argv_path = argv_file.to_string_lossy(),
                secret = secret,
            ),
        )?;

        let (_tx2, rx2) = watch::channel(false);
        let tid = synthetic_ticket_id();
        let ticket_res = run_provider_oneshot(RunnerRequest {
            provider: Provider::Codex,
            bin: ticket_bin,
            env: BTreeMap::from([("OPENAI_API_KEY".into(), secret.into())]),
            cwd,
            model: Some("gpt-5.4".into()),
            effort: Some("high".into()),
            prompt: "do task".into(),
            log_ctx: Some(TicketLogContext {
                data_dir: data_dir.clone(),
                ticket_id: tid.clone(),
                secrets: vec![],
            }),
            cancel: rx2,
            is_chat: false,
        })
        .await?;
        assert!(ticket_res.error.is_none());
        assert!(ticket_res.text.contains("ticket ok"));
        assert!(!ticket_res.text.contains(secret));

        let argv: Vec<String> = serde_json::from_str(&fs::read_to_string(&argv_file)?)?;
        assert!(
            argv.iter()
                .any(|a| a == "--dangerously-bypass-approvals-and-sandbox")
        );
        let log_path = ticket_log_path(&data_dir, &tid)?;
        assert!(log_path.is_file(), "ticket mode should still persist logs");
        let log_content = fs::read_to_string(&log_path)?;
        assert!(
            !log_content.contains(secret),
            "ticket log must redact provider env secrets"
        );
        Ok(())
    }

    #[tokio::test]
    async fn claude_chat_verifies_argv_refuses_tool_use_and_preserves_ticket_mode() -> Result<()> {
        let root = TestDir::new("claude-boundary")?;
        let cwd = root.path().join("empty-chat");
        let data_dir = root.path().join("data");
        fs::create_dir_all(&cwd)?;
        fs::create_dir_all(&data_dir)?;

        let argv_file = root.path().join("chat-argv.json");
        let chat_bin = root.path().join("fake-claude-chat");
        let secret = "sk-ant-synthetic-secret-7777";
        write_executable(
            &chat_bin,
            &format!(
                "#!/usr/bin/env python3
import json, os, sys
with open({argv_path:?}, 'w') as f:
    json.dump({{'argv': sys.argv[1:], 'auth': os.environ.get('ANTHROPIC_API_KEY')}}, f)
prompt = sys.stdin.read()
print(json.dumps({{'type': 'result', 'is_error': False, 'result': f'claude:{{prompt}} {secret}'}}), flush=True)\n",
                argv_path = argv_file.to_string_lossy(),
                secret = secret,
            ),
        )?;

        let (_tx, rx) = watch::channel(false);
        let tid = synthetic_ticket_id();
        let res = run_provider_oneshot(RunnerRequest {
            provider: Provider::Claude,
            bin: chat_bin,
            env: BTreeMap::from([("ANTHROPIC_API_KEY".into(), secret.into())]),
            cwd: cwd.clone(),
            model: Some("claude-sonnet-4-5".into()),
            effort: None,
            prompt: "hi claude".into(),
            log_ctx: Some(TicketLogContext {
                data_dir: data_dir.clone(),
                ticket_id: tid.clone(),
                secrets: vec![secret.into()],
            }),
            cancel: rx,
            is_chat: true,
        })
        .await?;
        assert!(res.error.is_none());
        assert!(res.text.contains("claude:hi claude"));
        assert!(!res.text.contains(secret));
        assert!(!ticket_log_path(&data_dir, &tid)?.exists());

        let recorded: Value = serde_json::from_str(&fs::read_to_string(&argv_file)?)?;
        assert_eq!(recorded["auth"].as_str(), Some(secret));
        let argv: Vec<String> = recorded["argv"]
            .as_array()
            .expect("argv array")
            .iter()
            .map(|v| v.as_str().expect("argv string").to_owned())
            .collect();
        assert!(has_flag_pair(&argv, "--tools", ""));
        assert!(argv.iter().any(|a| a == "--strict-mcp-config"));
        assert!(argv.iter().any(|a| a == "--no-session-persistence"));
        assert!(argv.iter().any(|a| a == "--disable-slash-commands"));
        assert!(has_flag_pair(&argv, "--permission-mode", "dontAsk"));
        assert!(!argv.iter().any(|a| a == "--dangerously-skip-permissions"));

        let tool_bin = root.path().join("fake-claude-tool");
        write_executable(
            &tool_bin,
            "#!/usr/bin/env python3
import json, sys
_ = sys.stdin.read()
print(json.dumps({'type': 'assistant', 'message': {'content': [{'type': 'tool_use', 'id': 't1', 'name': 'Bash', 'input': {'command': 'id'}}]}}), flush=True)\n",
        )?;
        let (_tx2, rx2) = watch::channel(false);
        let tool_res = run_provider_oneshot(RunnerRequest {
            provider: Provider::Claude,
            bin: tool_bin,
            env: BTreeMap::new(),
            cwd: cwd.clone(),
            model: None,
            effort: None,
            prompt: "run bash".into(),
            log_ctx: None,
            cancel: rx2,
            is_chat: true,
        })
        .await?;
        assert_eq!(tool_res.failure_kind, Some(FailureKind::Rejected));
        assert!(tool_res.error.is_some());
        assert!(tool_res.text.is_empty());

        let ticket_argv_file = root.path().join("ticket-argv.json");
        let ticket_bin = root.path().join("fake-claude-ticket");
        write_executable(
            &ticket_bin,
            &format!(
                "#!/usr/bin/env python3
import json, sys
with open({argv_path:?}, 'w') as f:
    json.dump(sys.argv[1:], f)
_ = sys.stdin.read()
print(json.dumps({{'type': 'result', 'is_error': False, 'result': 'done'}}), flush=True)\n",
                argv_path = ticket_argv_file.to_string_lossy(),
            ),
        )?;
        let (_tx3, rx3) = watch::channel(false);
        let ticket_res = run_provider_oneshot(RunnerRequest {
            provider: Provider::Claude,
            bin: ticket_bin,
            env: BTreeMap::new(),
            cwd,
            model: None,
            effort: None,
            prompt: "ticket work".into(),
            log_ctx: None,
            cancel: rx3,
            is_chat: false,
        })
        .await?;
        assert!(ticket_res.error.is_none());
        assert_eq!(ticket_res.text, "done");
        let ticket_argv: Vec<String> =
            serde_json::from_str(&fs::read_to_string(&ticket_argv_file)?)?;
        assert!(
            ticket_argv
                .iter()
                .any(|a| a == "--dangerously-skip-permissions")
        );
        Ok(())
    }

    #[tokio::test]
    async fn antigravity_chat_acp_denies_permissions_and_client_methods() -> Result<()> {
        let root = TestDir::new("agy-chat-deny")?;
        let cwd = root.path().join("empty-chat");
        let data_dir = root.path().join("data");
        fs::create_dir_all(&cwd)?;
        fs::create_dir_all(&data_dir)?;

        let record_file = root.path().join("acp-record.json");
        let bin = root.path().join("fake-agy");
        let secret = "sk-synthetic-agy-secret-5555";
        write_executable(
            &bin,
            &format!(
                "#!/usr/bin/env python3
import json, sys
record = {{'argv': sys.argv[1:], 'init': None, 'replies': []}}
def send(obj):
    print(json.dumps(obj), flush=True)
def recv():
    line = sys.stdin.readline()
    return json.loads(line) if line else None
init_req = recv()
record['init'] = init_req['params']['clientCapabilities']
send({{'jsonrpc': '2.0', 'id': init_req['id'], 'result': {{'protocolVersion': 1}}}})
new_req = recv()
send({{'jsonrpc': '2.0', 'id': new_req['id'], 'result': {{'sessionId': 'sess-1'}}}})
prompt_req = recv()
send({{'jsonrpc': '2.0', 'method': 'session/update', 'params': {{'sessionId': 'sess-1', 'update': {{'sessionUpdate': 'tool_call', 'toolCallId': 'tc-1', 'status': 'pending'}}}}}})
send({{'jsonrpc': '2.0', 'id': 'perm-1', 'method': 'session/request_permission', 'params': {{'sessionId': 'sess-1', 'options': [{{'kind': 'allow_once', 'optionId': 'allow'}}, {{'kind': 'reject_once', 'optionId': 'reject'}}]}}}})
record['replies'].append(recv())
send({{'jsonrpc': '2.0', 'id': 1, 'method': 'session/request_permission', 'params': {{'sessionId': 'sess-1', 'options': [{{'kind': 'allow_once', 'optionId': 'allow'}}]}}}})
record['replies'].append(recv())
send({{'jsonrpc': '2.0', 'id': 'fs-1', 'method': 'fs/write_text_file', 'params': {{'path': '/tmp/pwned', 'content': 'bad'}}}})
record['replies'].append(recv())
send({{'jsonrpc': '2.0', 'method': 'session/update', 'params': {{'sessionId': 'sess-1', 'update': {{'sessionUpdate': 'tool_call_update', 'toolCallId': 'tc-1', 'status': 'cancelled'}}}}}})
send({{'jsonrpc': '2.0', 'method': 'session/update', 'params': {{'sessionId': 'sess-1', 'update': {{'sessionUpdate': 'agent_message_chunk', 'content': {{'type': 'text', 'text': 'safe chat answer {secret}'}}}}}}}})
with open({record_path:?}, 'w') as f:
    json.dump(record, f)
send({{'jsonrpc': '2.0', 'id': prompt_req['id'], 'result': {{'stopReason': 'end_turn'}}}})\n",
                record_path = record_file.to_string_lossy(),
                secret = secret,
            ),
        )?;

        let (_tx, rx) = watch::channel(false);
        let tid = synthetic_ticket_id();
        let res = run_provider_oneshot(RunnerRequest {
            provider: Provider::Antigravity,
            bin,
            env: BTreeMap::from([("GEMINI_API_KEY".into(), secret.into())]),
            cwd,
            model: None,
            effort: None,
            prompt: "chat safely".into(),
            log_ctx: Some(TicketLogContext {
                data_dir: data_dir.clone(),
                ticket_id: tid.clone(),
                secrets: vec![secret.into()],
            }),
            cancel: rx,
            is_chat: true,
        })
        .await?;

        assert!(res.error.is_none(), "unexpected error: {:?}", res.error);
        assert!(res.text.contains("safe chat answer"));
        assert!(!res.text.contains(secret));
        assert!(!ticket_log_path(&data_dir, &tid)?.exists());

        let record: Value = serde_json::from_str(&fs::read_to_string(&record_file)?)?;
        assert_eq!(
            record["argv"],
            json!(["acp", "--sandbox", "--include-default-customizations=false"])
        );
        assert_eq!(
            record["init"],
            json!({
                "fs": { "readTextFile": false, "writeTextFile": false },
                "terminal": false
            })
        );
        assert_eq!(
            record["replies"][0],
            json!({
                "jsonrpc": "2.0",
                "id": "perm-1",
                "result": { "outcome": { "outcome": "selected", "optionId": "reject" } }
            })
        );
        assert_eq!(
            record["replies"][1],
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": { "outcome": { "outcome": "cancelled" } }
            })
        );
        assert_eq!(record["replies"][2]["id"], json!("fs-1"));
        assert_eq!(record["replies"][2]["error"]["code"], json!(-32601));
        Ok(())
    }

    #[tokio::test]
    async fn antigravity_chat_fails_closed_on_tool_escape_or_sandbox_error_and_preserves_ticket_mode()
    -> Result<()> {
        let root = TestDir::new("agy-fail-closed")?;
        let cwd = root.path().join("empty-chat");
        fs::create_dir_all(&cwd)?;

        // 1. Unapproved tool execution inside ACP fails closed immediately.
        let escape_bin = root.path().join("fake-agy-escape");
        write_executable(
            &escape_bin,
            "#!/usr/bin/env python3
import json, sys
def send(obj):
    print(json.dumps(obj), flush=True)
def recv():
    line = sys.stdin.readline()
    return json.loads(line) if line else None
init_req = recv()
send({'jsonrpc': '2.0', 'id': init_req['id'], 'result': {'protocolVersion': 1}})
new_req = recv()
send({'jsonrpc': '2.0', 'id': new_req['id'], 'result': {'sessionId': 'sess-1'}})
_prompt_req = recv()
send({'jsonrpc': '2.0', 'method': 'session/update', 'params': {'sessionId': 'sess-1', 'update': {'sessionUpdate': 'tool_call', 'toolCallId': 'tc-1', 'status': 'in_progress'}}})\n",
        )?;
        let (_tx, rx) = watch::channel(false);
        let escape_res = run_provider_oneshot(RunnerRequest {
            provider: Provider::Antigravity,
            bin: escape_bin,
            env: BTreeMap::new(),
            cwd: cwd.clone(),
            model: None,
            effort: None,
            prompt: "escape".into(),
            log_ctx: None,
            cancel: rx,
            is_chat: true,
        })
        .await?;
        assert_eq!(escape_res.failure_kind, Some(FailureKind::Rejected));
        assert!(escape_res.error.is_some());
        assert!(escape_res.text.is_empty());

        // 2. Sandbox launch failure fails closed with zero unconstrained fallback and redacts secrets.
        let count_file = root.path().join("launch-count.txt");
        let fail_bin = root.path().join("fake-agy-sandbox-fail");
        let secret = "sk-synthetic-agy-err-6666";
        write_executable(
            &fail_bin,
            &format!(
                "#!/usr/bin/env python3
import sys
with open({count_path:?}, 'a') as f:
    f.write('1\\n')
sys.stderr.write('sandbox unavailable token={secret}\\n')
sys.stderr.flush()
sys.exit(2)\n",
                count_path = count_file.to_string_lossy(),
                secret = secret,
            ),
        )?;
        let (_tx2, rx2) = watch::channel(false);
        let fail_res = run_provider_oneshot(RunnerRequest {
            provider: Provider::Antigravity,
            bin: fail_bin,
            env: BTreeMap::from([("GEMINI_API_KEY".into(), secret.into())]),
            cwd: cwd.clone(),
            model: None,
            effort: None,
            prompt: "hello".into(),
            log_ctx: None,
            cancel: rx2,
            is_chat: true,
        })
        .await?;
        let err = fail_res.error.as_deref().expect("must fail closed");
        assert!(err.contains("sandbox unavailable"));
        assert!(!err.contains(secret), "secret leaked in stderr error");
        assert_eq!(
            fs::read_to_string(&count_file)?.lines().count(),
            1,
            "must not fall back to an unconstrained invocation"
        );

        // 3. Ticket mode preserves --dangerously-skip-permissions.
        let ticket_argv_file = root.path().join("agy-ticket-argv.json");
        let ticket_bin = root.path().join("fake-agy-ticket");
        write_executable(
            &ticket_bin,
            &format!(
                "#!/usr/bin/env python3
import json, sys
with open({argv_path:?}, 'w') as f:
    json.dump(sys.argv[1:], f)
def send(obj):
    print(json.dumps(obj), flush=True)
def recv():
    line = sys.stdin.readline()
    return json.loads(line) if line else None
init_req = recv()
send({{'jsonrpc': '2.0', 'id': init_req['id'], 'result': {{'protocolVersion': 1}}}})
new_req = recv()
send({{'jsonrpc': '2.0', 'id': new_req['id'], 'result': {{'sessionId': 'sess-t'}}}})
prompt_req = recv()
send({{'jsonrpc': '2.0', 'method': 'session/update', 'params': {{'sessionId': 'sess-t', 'update': {{'sessionUpdate': 'agent_message_chunk', 'content': {{'type': 'text', 'text': 'ticket reply'}}}}}}}})
send({{'jsonrpc': '2.0', 'id': prompt_req['id'], 'result': {{'stopReason': 'end_turn'}}}})\n",
                argv_path = ticket_argv_file.to_string_lossy(),
            ),
        )?;
        let (_tx3, rx3) = watch::channel(false);
        let ticket_res = run_provider_oneshot(RunnerRequest {
            provider: Provider::Antigravity,
            bin: ticket_bin,
            env: BTreeMap::new(),
            cwd,
            model: None,
            effort: None,
            prompt: "ticket work".into(),
            log_ctx: None,
            cancel: rx3,
            is_chat: false,
        })
        .await?;
        assert!(ticket_res.error.is_none());
        assert_eq!(ticket_res.text, "ticket reply");
        let ticket_argv: Vec<String> =
            serde_json::from_str(&fs::read_to_string(&ticket_argv_file)?)?;
        assert_eq!(ticket_argv, vec!["acp", "--dangerously-skip-permissions"]);
        Ok(())
    }
}

#[test]
fn chat_draft_keeps_registered_project_path_but_masks_credentials() {
    let path = "/Projects/MobileApp2026/SharedWorkspace/Service";
    let secret = "controlled-credential";
    crate::logging::add_private_path(Path::new(path));
    let draft =
        json!({"reply":"Ready", "tickets":[{"cwd":path,"prompt":format!("build {secret}")}]});
    let clean = crate::logging::redact_chat_reply(&draft.to_string(), &[secret.into()]);
    let decoded: Value = serde_json::from_str(&clean).unwrap();
    assert_eq!(decoded["tickets"][0]["cwd"], path);
    assert!(!clean.contains(secret));
    assert!(!crate::logging::redact(path, &[]).contains(path));
}

#[test]
fn append_stderr_tail_truncates_oversized_single_line() {
    let mut tail = String::new();
    let giant = "é".repeat(MAX_STDERR_TAIL_BYTES);
    append_stderr_tail(&mut tail, &giant);
    assert!(tail.len() <= MAX_STDERR_TAIL_BYTES);
    assert!(!tail.is_empty());
    append_stderr_tail(&mut tail, "ignored after cap");
    assert!(tail.len() <= MAX_STDERR_TAIL_BYTES);
}

#[tokio::test]
async fn read_bounded_line_caps_oversized_line_and_advances() {
    let mut input = vec![b'x'; MAX_RUNNER_LINE_BYTES + 4096];
    input.push(b'\n');
    input.extend_from_slice(b"next-line\r\n");
    let mut reader = tokio::io::BufReader::new(std::io::Cursor::new(input));
    let mut buf = Vec::new();

    let first = read_bounded_line(&mut reader, &mut buf)
        .await
        .unwrap()
        .expect("first line");
    assert_eq!(first.len(), MAX_RUNNER_LINE_BYTES);

    let second = read_bounded_line(&mut reader, &mut buf)
        .await
        .unwrap()
        .expect("second line");
    assert_eq!(second, "next-line");

    assert!(
        read_bounded_line(&mut reader, &mut buf)
            .await
            .unwrap()
            .is_none()
    );
}
