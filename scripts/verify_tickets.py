#!/usr/bin/env python3
"""Controlled real-process acceptance checks for linear signed tickets, remote control,
stateless node_chat, MCP HTTP/stdio parity, and public forwarding nodes.

Uses only isolated temporary Node directories and a controlled fake `codex` script fixture.
Never calls a real AI Provider, reads real device directories, or prints secrets.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import secrets
import shutil
import signal
import sqlite3
import stat
import subprocess
import sys
import urllib.error
import urllib.request
import uuid

_SCRIPT_DIR = str(Path(__file__).resolve().parent)
if _SCRIPT_DIR not in sys.path:
    sys.path.insert(0, _SCRIPT_DIR)

from verification_harness import (  # noqa: E402
    private_json,
    reserve_loopback_port,
    stop_owned_process,
    wait_for_deadline,
)

EXPECTED_TABLES = {
    "addresses",
    "identity_meta",
    "invites",
    "networks",
    "ticket_heads",
    "ticket_log",
    "tickets",
    "ticket_runs",
    "bot_profiles",
    "bot_proposals",
    "bot_receipts",
    "bot_turns",
}
FORBIDDEN_LEGACY_TABLES = {
    "events",
    "pending_events",
    "conversations",
    "messages",
    "bots",
    "triage_events",
}


def require(condition, message):
    if not condition:
        raise AssertionError(message)


BOT_METHODS = {"bot_list", "bot_create", "bot_get", "bot_update", "bot_send", "bot_decide"}


def require_mcp_catalog(tools):
    expected = {
        "nodes", "node_settings", "configure_node", "configure_provider", "probe_providers",
        "ticket_create", "ticket_list", "ticket_get", "ticket_cancel", "ticket_logs",
        "node_chat", "read_logs", "create_invite", "join_requests",
    } | BOT_METHODS
    by_name = {tool["name"]: tool["inputSchema"] for tool in tools}
    require(len(by_name) == len(tools), "duplicate MCP tool names")
    require(set(by_name) == {"vibeface_" + method for method in expected}, "unexpected MCP catalog")
    standalone = by_name["vibeface_ticket_create"]["properties"]
    require(not {"conversation_id", "bot_id"} & standalone.keys(), "standalone ticket unexpectedly bound to a Bot")
    for method in BOT_METHODS:
        schema = by_name["vibeface_" + method]
        require(schema["additionalProperties"] is False, f"{method} must reject extra fields")
        require("api_key" not in schema["properties"], f"{method} accepts a provider secret")


def _http_json(url, method="GET", body=None, headers=None, allow_status=None):
    data = json.dumps(body).encode() if body is not None else None
    req_headers = {"User-Agent": "vibeface-verify/1.0"}
    if data is not None:
        req_headers["Content-Type"] = "application/json"
    if headers:
        req_headers.update(headers)
    req = urllib.request.Request(url, data=data, headers=req_headers, method=method)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with opener.open(req, timeout=15) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
            return resp.status, (json.loads(raw) if raw.strip() else {})
    except urllib.error.HTTPError as err:
        if allow_status and err.code in allow_status:
            raw = err.read().decode("utf-8", errors="replace")
            try:
                parsed = json.loads(raw) if raw.strip() else {}
            except ValueError:
                parsed = {"raw": raw}
            return err.code, parsed
        raise


def write_fake_codex(run_dir: Path) -> Path:
    """Create a tiny deterministic fake `codex` binary that speaks `--json`."""
    script = run_dir / "fake-codex"
    script.write_text(
        "#!/usr/bin/env python3\n"
        "import json, os, sys, time\n"
        "prompt = sys.stdin.read()\n"
        "if 'SLEEP_FOR_CANCEL' in prompt:\n"
        "    print(json.dumps({'type': 'turn.started'}), flush=True)\n"
        "    time.sleep(30)\n"
        "    sys.exit(0)\n"
        "secret = os.environ.get('OPENAI_API_KEY', '')\n"
        "line = 'fake-codex-ok: ' + prompt.strip().replace('\\n', ' ')[:120]\n"
        "if secret:\n"
        "    print(json.dumps({'type': 'item.completed', 'item': {'type': 'log', 'text': 'key=' + secret}}), flush=True)\n"
        "print(json.dumps({'type': 'item.completed', 'item': {'type': 'agent_message', 'text': line}}), flush=True)\n"
    )
    script.chmod(script.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return script


class LinearNode:
    def __init__(self, run_dir: Path, name: str, binary: Path, core_binary: Path, workspace: Path, *,
                 extra_init_args: list[str] | None = None, ports: set[int] | None = None):
        self.name = name
        self.binary = binary
        self.core_binary = core_binary
        self.workspace = workspace
        self.data_dir = run_dir / f"node-{name}"
        self.client_dir = run_dir / f"client-{name}"
        self.log_path = run_dir / f"node-{name}.log"
        self.ports = ports if ports is not None else set()
        self.port = reserve_loopback_port(protocols=("tcp", "udp"), assigned=self.ports)
        self.local_port = reserve_loopback_port(protocols=("tcp",), assigned=self.ports)
        self.url = f"http://127.0.0.1:{self.port}"
        self.passphrase = f"test-pass-{secrets.token_hex(12)}"
        self.passphrase_file = run_dir / f"pass-{name}.txt"
        self.process: subprocess.Popen | None = None
        self.log_handle = None
        self.device_id: str | None = None
        self.network_id: str | None = None
        self.extra_init_args = extra_init_args or []

    def env(self) -> dict[str, str]:
        env = os.environ.copy()
        env["VIBEFACE_CORE_BIN"] = str(self.core_binary)
        env["VIBEFACE_CLIENT_PASSPHRASE"] = self.passphrase
        env.pop("VIBEFACE_DATA_DIR", None)
        return env

    def init(self):
        fd = os.open(self.passphrase_file, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w") as out:
            out.write(self.passphrase + "\n")
        cmd = [
            str(self.binary), "init",
            "--data-dir", str(self.data_dir),
            "--listen", f"127.0.0.1:{self.port}",
            "--local-listen", f"127.0.0.1:{self.local_port}",
            *([] if "--mesh-network" in self.extra_init_args else ["--no-mesh"]),
            *self.extra_init_args,
        ]
        subprocess.run(cmd, env=self.env(), check=True, capture_output=True, text=True)

    def start(self):
        self.log_handle = open(self.log_path, "ab")
        cmd = [
            str(self.binary), "serve",
            "--data-dir", str(self.data_dir),
        ]
        self.process = subprocess.Popen(
            cmd,
            env=self.env(),
            stdout=self.log_handle,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )

        def ready():
            if self.process and self.process.poll() is not None:
                raise RuntimeError(f"Node {self.name} exited early with code {self.process.returncode}")
            if "--no-web" in self.extra_init_args:
                status = self.cli("status", "--json", "--data-dir", str(self.data_dir), input_text="", check=False)
                if status.returncode == 0:
                    info = json.loads(status.stdout)
                    if info.get("status") == "running":
                        require(info["web_enabled"] is False, "headless Node unexpectedly enabled Web")
                        self.device_id = info["device_id"]
                        return info
                return None
            try:
                status, info = _http_json(f"{self.url}/api/info")
                if status == 200 and info.get("device_id"):
                    self.device_id = info["device_id"]
                    return info
            except Exception:
                return None
            return None

        return wait_for_deadline(f"Node {self.name} ready", ready, timeout=30)

    def stop(self):
        if self.process is not None:
            stop_owned_process(
                self.process,
                terminate=lambda: os.killpg(self.process.pid, signal.SIGTERM),
                kill=lambda: os.killpg(self.process.pid, signal.SIGKILL),
            )
            self.process = None
        if self.log_handle is not None:
            self.log_handle.close()
            self.log_handle = None

    def cli(self, *args: str, input_text: str | None = None, check: bool = True) -> subprocess.CompletedProcess:
        cmd = [str(self.binary), *args]
        return subprocess.run(
            cmd,
            env=self.env(),
            input=input_text,
            text=True,
            capture_output=True,
            check=check,
            timeout=60,
        )

    def client_args(self) -> list[str]:
        return [
            "--data-dir", str(self.data_dir),
            "--client-dir", str(self.client_dir),
            "--passphrase-file", str(self.passphrase_file),
            "--url", self.url,
            "--node", self.device_id or "",
            "--json",
        ]

    def create_network(self, run_dir: Path) -> str:
        recovery = run_dir / f"recovery-{self.name}.json"
        rec_pw_file = run_dir / f"rec-pass-{self.name}.txt"
        rec_pw = f"rec-{secrets.token_hex(12)}"
        wfd = os.open(rec_pw_file, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(wfd, "w") as out:
            out.write(rec_pw + "\n")
        r_fd = os.open(rec_pw_file, os.O_RDONLY)
        pr_fd = os.open(self.passphrase_file, os.O_RDONLY)
        try:
            cmd = [
                str(self.binary), "client",
                "--data-dir", str(self.data_dir),
                "--client-dir", str(self.client_dir),
                "--passphrase-fd", str(pr_fd),
                "--url", self.url,
                "--node", self.device_id or "",
                "--json",
                "create-network",
                "--recovery-file", str(recovery),
                "--name", f"cli-{self.name}",
                "--node-name", self.name,
                "--recovery-password-fd", str(r_fd),
            ]
            res = subprocess.run(
                cmd,
                env=self.env(),
                pass_fds=(r_fd, pr_fd),
                text=True,
                capture_output=True,
                check=True,
                timeout=30,
            )
        finally:
            os.close(r_fd)
            os.close(pr_fd)
            if rec_pw_file.exists():
                rec_pw_file.unlink()
        data = json.loads(res.stdout)
        self.network_id = data["network_id"]
        return self.network_id

    def db_tables(self) -> set[str]:
        db_path = self.data_dir / "node.sqlite3"
        with sqlite3.connect(f"file:{db_path}?mode=ro", uri=True) as db:
            return {
                row[0]
                for row in db.execute(
                    "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'"
                ).fetchall()
            }

    def db_counts(self) -> dict[str, int]:
        db_path = self.data_dir / "node.sqlite3"
        with sqlite3.connect(f"file:{db_path}?mode=ro", uri=True) as db:
            return {
                t: db.execute(f"SELECT count(*) FROM {t}").fetchone()[0]
                for t in ("ticket_log", "tickets", "ticket_runs")
            }

    def verify_linear_log(self):
        db_path = self.data_dir / "node.sqlite3"
        with sqlite3.connect(f"file:{db_path}?mode=ro", uri=True) as db:
            rows = db.execute(
                "SELECT author, seq, prev, hash FROM ticket_log WHERE network_id=? ORDER BY author, seq",
                (self.network_id,),
            ).fetchall()
            heads = dict(
                (a, (s, h))
                for a, s, h in db.execute(
                    "SELECT author, max_seq, head_hash FROM ticket_heads WHERE network_id=?",
                    (self.network_id,),
                ).fetchall()
            )
            integrity = db.execute("PRAGMA quick_check(1)").fetchone()[0]
        require(integrity == "ok", f"PRAGMA quick_check failed: {integrity}")
        prev_by_author: dict[str, tuple[int, str]] = {}
        for author, seq, prev, entry_hash in rows:
            exp_seq, exp_prev = prev_by_author.get(author, (0, None))
            require(seq == exp_seq + 1 and prev == exp_prev, "ticket_log must be strictly linear")
            prev_by_author[author] = (seq, entry_hash)
        require(heads == prev_by_author, "ticket_heads must match ticket_log tail")
        return {"entries": len(rows), "authors": len(heads)}

    def configure_fake_codex(self, fake_codex: Path, secret_value: str | None = None):
        env_patch = {"OPENAI_API_KEY": secret_value} if secret_value else {}
        payload = {
            "provider": "codex",
            "execution": True,
            "bin": str(fake_codex),
            "env": env_patch,
        }
        res = self.cli("call", "--data-dir", str(self.data_dir), "rpc", json.dumps({"method": "configure_provider", **payload}))
        return json.loads(res.stdout)


def run_private_relay_checks(run_dir, binary, core_binary, workspace, record_check):
    """An unrestricted Web gateway still needs a valid credential for a private relay."""
    ports = set()
    address = f"127.0.0.1:{reserve_loopback_port(protocols=('tcp',), assigned=ports)}"
    url = "http://" + address
    keys = [run_dir / ("operator-" + name) for name in ("valid", "invalid")]
    nodes = []

    def node(name, args):
        current = LinearNode(run_dir, name, binary, core_binary, workspace, ports=ports,
                             extra_init_args=args)
        nodes.append(current)
        current.init()
        current.start()
        return current

    def connected(current):
        health = current.cli("mesh", "--data-dir", str(current.data_dir), "status", "--json",
                             input_text="", check=False)
        require(health.returncode == 0, "could not inspect the running relay client")
        relays = json.loads(health.stdout)["home_relays"]
        require(isinstance(relays, list), "no live relay status")
        return any(r["url"].rstrip("/") == url and r["connected"] for r in relays)

    try:
        for key in keys:
            fd = os.open(key, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            with os.fdopen(fd, "w") as out:
                out.write(secrets.token_hex(32) + "\n")
        relay = node("Relay", ["--forward-any", "--relay-listen", address,
                               "--relay-url", url, "--relay-operator-token", str(keys[0])])
        denied = node("Denied", ["--relay", url, "--relay-token", f"{url}={keys[1]}"])
        allowed = node("Allowed", ["--relay", url, "--relay-token", f"{url}={keys[0]}"])
        wait_for_deadline("authenticated relay connection", lambda: connected(allowed), timeout=30)
        require(not connected(denied), "Web forwarding admitted an invalid relay credential")
        relay.stop()
        relay.start()
        wait_for_deadline("relay after restart", lambda: connected(relay), timeout=30)
        wait_for_deadline("client after restart", lambda: connected(allowed), timeout=30)
        require(not connected(denied), "relay accepted an invalid token after restart")
        record_check("gateway-and-private-relay-have-independent-admission")
    finally:
        for current in reversed(nodes):
            current.stop()
        for key in keys:
            key.unlink(missing_ok=True)


def run_ticket_checks(node: LinearNode, fake_codex: Path, record_check, *, check_mcp: bool = False):
    tables = node.db_tables()
    require(not (tables & FORBIDDEN_LEGACY_TABLES), f"legacy tables present: {tables & FORBIDDEN_LEGACY_TABLES}")
    require(tables == EXPECTED_TABLES, f"unexpected schema: {tables ^ EXPECTED_TABLES}")
    record_check("schema-bots-and-tickets", tables=len(tables))

    secret_val = "sk-synthetic-test-secret-" + secrets.token_hex(8)
    cfg_res = node.configure_fake_codex(fake_codex, secret_value=secret_val)
    require(secret_val not in json.dumps(cfg_res), "configure_provider leaked secret env value")
    settings_res = json.loads(node.cli("client", *node.client_args(), "node-settings").stdout)
    require(secret_val not in json.dumps(settings_res), "node_settings leaked secret env value")
    record_check("settings-no-secret-leak")

    # Create ticket and verify completion + local log redaction + idempotency.
    create_args = [
        "ticket", *node.client_args(), "create",
        "--title", "Smoke check",
        "--prompt", "hello linear ticket token=fixture-first",
        "--cwd", str(node.workspace),
        "--agent", "codex",
        "--call-ref", "verify-ref-1",
    ]
    created = json.loads(node.cli(*create_args).stdout)
    tid = created["ticket_id"]
    dup = json.loads(node.cli(*create_args).stdout)
    require(dup["ticket_id"] == tid, "duplicate call_ref must return same ticket_id")
    require("fixture-first" not in created["prompt"], "credential-shaped text leaked into the ticket")
    changed = create_args.copy()
    changed[changed.index("--prompt") + 1] = "hello linear ticket token=fixture-different"
    collision = node.cli(*changed, input_text="", check=False)
    require(collision.returncode != 0 and not collision.stdout
            and json.loads(collision.stderr)["error"]["code"] == "request_refused",
            "conflicting request reused an existing receipt")

    def finished():
        detail = json.loads(node.cli("ticket", *node.client_args(), "get", tid).stdout)
        return detail if detail["state"] == "finished" else None

    detail = wait_for_deadline("ticket finished", finished, timeout=30)
    require(detail["outcome"] == "completed", f"unexpected outcome: {detail}")
    require("fake-codex-ok" in detail["result_text"], f"unexpected result: {detail['result_text']}")

    logs = json.loads(node.cli("ticket", *node.client_args(), "logs", tid).stdout)
    require(secret_val not in json.dumps(logs), "ticket_logs leaked secret env value")
    require(logs["total_bytes"] > 0, "expected local ticket log bytes")
    log_file = node.data_dir / "ticket-logs" / f"{tid}.jsonl"
    if os.name == "posix":
        require((log_file.stat().st_mode & 0o777) == 0o600, "ticket log must be mode 0600")
    counts = node.db_counts()
    require(counts["tickets"] == 1, f"expected 1 ticket row after duplicate call_ref, got {counts}")
    record_check("ticket-lifecycle-idempotent-redacted", ticket_id=tid, log_bytes=logs["total_bytes"])

    log_info = node.verify_linear_log()
    record_check("linear-ticket-log-contiguous", **log_info)

    if check_mcp:
        tok_file = node.data_dir.parent / f"mcp-tok-{uuid.uuid4().hex[:8]}.json"
        tok_meta = json.loads(
            node.cli("mcp", "--data-dir", str(node.data_dir), "token", "create", "--label", "verify", "--secret-output", str(tok_file)).stdout
        )
        token_id = tok_meta["token_id"]
        try:
            tok_val = json.loads(tok_file.read_text())["token"]
            hdr = {"Authorization": f"Bearer {tok_val}"}
            status, body = _http_json(
                f"{node.url}/mcp",
                method="POST",
                body={"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}},
                headers=hdr,
            )
            require(status == 200, f"MCP tools/list HTTP {status}")
            tools = body["result"]["tools"]
            require_mcp_catalog(tools)
            status, response = _http_json(
                f"{node.url}/mcp", method="POST", headers=hdr,
                body={"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
                    "name": "vibeface_bot_list", "arguments": {}}},
            )
            require(status == 200 and response["result"]["structuredContent"]["bots"] == [],
                    "HTTP MCP could not read the initial Bot list")
            record_check("mcp-http-bots-and-tickets", tools=len(tools))
        finally:
            if tok_file.exists():
                tok_file.unlink()
            node.cli("mcp", "--data-dir", str(node.data_dir), "token", "revoke", token_id)
        code, _ = _http_json(
            f"{node.url}/mcp",
            method="POST",
            body={"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
            headers=hdr,
            allow_status={401},
        )
        require(code == 401, f"expected 401 after token revoke, got {code}")
        record_check("mcp-token-revoked-401")


def run_chat_and_cancel_checks(node: LinearNode, fake_codex: Path, record_check):
    node.configure_fake_codex(fake_codex)
    before = node.db_counts()
    reply = json.loads(node.cli("chat", *node.client_args(), "--message", "stateless ping").stdout)
    require("fake-codex-ok" in reply["text"], f"unexpected chat reply: {reply}")
    after = node.db_counts()
    require(before == after, f"stateless chat mutated SQLite: {before} -> {after}")
    require(not (node.data_dir / "ticket-logs").exists(), "stateless chat must not create ticket-logs/")
    record_check("stateless-chat-zero-persistence")

    created = json.loads(
        node.cli(
            "ticket", *node.client_args(), "create",
            "--title", "Cancel test",
            "--prompt", "SLEEP_FOR_CANCEL",
            "--cwd", str(node.workspace),
            "--agent", "codex",
            "--call-ref", "verify-cancel-1",
        ).stdout
    )
    tid = created["ticket_id"]
    node.cli("ticket", *node.client_args(), "cancel", tid, "--reason", "verify cancel")

    def cancelled():
        d = json.loads(node.cli("ticket", *node.client_args(), "get", tid).stdout)
        return d if d["state"] == "cancelled" else None

    wait_for_deadline("ticket cancelled", cancelled, timeout=15)
    record_check("ticket-cancel-terminal", ticket_id=tid)


def run_mode(options, mode_name: str, dir_prefix: str):
    binary = options.binary.resolve(strict=True)
    core_binary = (options.core_binary or binary.with_name("vibeface-core")).resolve(strict=True)
    options.artifacts.mkdir(parents=True, exist_ok=True)
    run_dir = options.artifacts.resolve() / (dir_prefix + uuid.uuid4().hex[:10])
    run_dir.mkdir(mode=0o700)
    workspace = run_dir / "workspace"
    workspace.mkdir(mode=0o700)
    fake_codex = write_fake_codex(run_dir)
    report = {
        "status": "running",
        "mode": mode_name,
        "provider_calls": 0,
        "checks": [],
    }
    node = None

    def record_check(name: str, **meta):
        report["checks"].append({"check": name, **meta})
        print(f"PASS [{mode_name}] {name}", flush=True)

    try:
        if mode_name == "public-node":
            node = LinearNode(run_dir, "PUB", binary, core_binary, workspace, extra_init_args=["--forward-any"])
            node.init()
            info = node.start()
            require(info.get("device_id") == node.device_id, "public node serves device_id")
            code, _ = _http_json(
                f"{node.url}/api/local/setup",
                method="POST",
                body={},
                headers={"Origin": node.url},
                allow_status={404},
            )
            require(code == 404, f"expected 404 on /api/local/setup, got {code}")
            code, _ = _http_json(
                f"{node.url}/api/gateway/attach",
                allow_status={400, 401, 403, 405, 426},
            )
            require(
                code in (400, 401, 403, 405, 426),
                f"unexpected gateway attach status {code}",
            )
            record_check("public-node-forwarding-endpoints", device_id=node.device_id)
            node.stop()
            run_private_relay_checks(run_dir, binary, core_binary, workspace, record_check)
        elif mode_name == "npm-service":
            ver = subprocess.run([str(binary), "--version"], check=True, capture_output=True, text=True)
            require(bool(ver.stdout.strip()), "version output non-empty")
            caps = json.loads(subprocess.run([str(binary), "client", "capabilities"], check=True, capture_output=True, text=True).stdout)
            require(caps.get("schema_version") == 1, "capabilities schema_version == 1")
            node = LinearNode(run_dir, "NPM", binary, core_binary, workspace, extra_init_args=["--root", str(workspace)])
            node.init()
            node.start()
            node.create_network(run_dir)
            items = json.loads(node.cli("ticket", *node.client_args(), "list").stdout)
            require(items["tickets"] == [], "fresh node has zero tickets")
            record_check("npm-service-smoke", version=ver.stdout.strip())
        elif mode_name == "mesh":
            from verify_bots import run_discovery_checks

            run_discovery_checks(binary, core_binary, workspace, run_dir, record_check)
        elif mode_name == "memory-sync":
            from verify_bots import run_bot_checks

            node = LinearNode(run_dir, "BOT", binary, core_binary, workspace, extra_init_args=["--root", str(workspace)])
            node.init()
            node.cli("config", "--json", "--data-dir", str(node.data_dir),
                     "set", "network.bind", f"127.0.0.1:{node.port}", input_text="")
            node.start()
            node.create_network(run_dir)
            run_bot_checks(node, run_dir, record_check)
        elif mode_name == "chat-agent":
            node = LinearNode(run_dir, "CHAT", binary, core_binary, workspace, extra_init_args=["--root", str(workspace)])
            node.init()
            node.start()
            node.create_network(run_dir)
            run_chat_and_cancel_checks(node, fake_codex, record_check)
        elif mode_name == "phase5":
            node = LinearNode(run_dir, "P5", binary, core_binary, workspace, extra_init_args=["--root", str(workspace)])
            node.init()
            node.start()
            node.create_network(run_dir)
            run_ticket_checks(node, fake_codex, record_check)
            node.stop()
            node.start()
            st = json.loads(node.cli("status", "--data-dir", str(node.data_dir), "--json").stdout)
            require(bool(st.get("device_id")), "status returns device_id")
            node.verify_linear_log()
            record_check("phase5-restart-status-and-integrity")
        else:
            node = LinearNode(run_dir, "A", binary, core_binary, workspace, extra_init_args=["--root", str(workspace)])
            node.init()
            node.start()
            node.create_network(run_dir)
            run_ticket_checks(node, fake_codex, record_check, check_mcp=True)
        report["status"] = "passed"
    except BaseException as error:
        report["status"] = "failed"
        report["failure"] = {"type": type(error).__name__, "message": str(error)}
        raise
    finally:
        if node is not None:
            node.stop()
        private_json(run_dir / "report.json", report)
        print("REPORT " + str(run_dir / "report.json"), flush=True)
