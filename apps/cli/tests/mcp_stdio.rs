use std::process::{Command, Stdio};

#[test]
fn mcp_subprocess_fails_cleanly_without_tty_and_keeps_stdout_empty() {
    let missing =
        std::env::temp_dir().join(format!("vibeface-mcp-missing-{}", uuid::Uuid::new_v4()));
    let output = Command::new(env!("CARGO_BIN_EXE_vibeface"))
        .args(["mcp", "--client-dir"])
        .arg(&missing)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn vibeface mcp");
    assert!(!output.status.success());
    assert!(
        output.stdout.is_empty(),
        "stdout must contain no non-JSON-RPC output on startup failure"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.trim().is_empty());
}

#[test]
fn mcp_help_exposes_serve_approve_code_and_token_subcommands() {
    let output = Command::new(env!("CARGO_BIN_EXE_vibeface"))
        .args(["mcp", "--help"])
        .output()
        .expect("spawn vibeface mcp --help");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    for expected in ["serve", "approve-code", "token"] {
        assert!(stdout.contains(expected), "missing {expected} in {stdout}");
    }
}
