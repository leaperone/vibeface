#!/usr/bin/env python3
"""Exercise the Vibeface CLI client and stdio MCP server against an owned Core process."""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import sys
import uuid

_SCRIPT_DIR = str(Path(__file__).resolve().parent)
if _SCRIPT_DIR not in sys.path:
    sys.path.insert(0, _SCRIPT_DIR)

from verification_harness import private_json, wait_for_deadline  # noqa: E402
from verify_tickets import (  # noqa: E402
    BOT_METHODS, LinearNode, require, require_mcp_catalog, run_ticket_checks, write_fake_codex,
)


def exercise_bot(node):
    def bot(*args):
        result = node.cli("bot", *node.client_args(), *args, input_text="", check=False)
        require(result.returncode == 0, f"bot {args[0]} failed")
        return json.loads(result.stdout)

    create = ("create", "--name", "Build", "--memory", "Keep symbols", "--agent", "codex",
              "--cwd", str(node.workspace), "--target-node", node.device_id, "--call-ref", "cli-new")
    profile = bot(*create)
    bid = profile["bot_id"]
    require(bot(*create)["bot_id"] == bid, "repeated CLI creation duplicated a Bot")
    update = ("update", bid, "--revision", profile["revision"], "--name", "Build", "--agent", "codex",
              "--memory", "Prefer debug builds", "--cwd", str(node.workspace), "--target-node", node.device_id,
              "--call-ref", "cli-edit")
    edited = bot(*update)
    require(edited["revision"] != profile["revision"] and edited["memory"] == "Prefer debug builds",
            "updated CLI profile missing")
    require(bot(*update)["revision"] == edited["revision"], "duplicate CLI update changed revision")
    before = node.db_counts()["tickets"]
    bot("send", bid, "--content", "Compile the project", "--intent", "ticket", "--call-ref", "cli-ask")

    def proposal():
        thread = bot("get", bid)
        return next((p for m in thread["messages"] for p in m["proposals"]), None)

    draft = wait_for_deadline("CLI Bot proposal", proposal, timeout=20)
    require(draft["state"] == "pending" and node.db_counts()["tickets"] == before,
            "creating a draft ran a ticket")
    bot("decide", bid, "--proposal-id", draft["proposal_id"], "--decision", "dismiss", "--call-ref", "cli-no")
    require(proposal()["state"] == "dismissed" and node.db_counts()["tickets"] == before,
            "dismissing a proposal ran a ticket")
    return bid


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--core-binary", required=True, type=Path)
    parser.add_argument("--artifacts", required=True, type=Path)
    args = parser.parse_args()

    binary = args.binary.resolve(strict=True)
    core_binary = args.core_binary.resolve(strict=True)
    args.artifacts.mkdir(parents=True, exist_ok=True)
    run_dir = args.artifacts.resolve() / ("cli-process-" + uuid.uuid4().hex[:10])
    run_dir.mkdir(mode=0o700)
    workspace = run_dir / "workspace"
    workspace.mkdir(mode=0o700)
    fake_codex = write_fake_codex(run_dir)
    report = {"status": "running", "checks": []}
    node = None

    def record_check(name: str, **meta):
        report["checks"].append({"check": name, "status": "pass", **meta})
        print(f"PASS [cli-client] {name}", flush=True)

    try:
        node = LinearNode(run_dir, "CLI", binary, core_binary, workspace, extra_init_args=["--root", str(workspace)])
        caps = json.loads(node.cli("client", "capabilities").stdout)
        require(caps.get("schema_version") == 1, "capabilities schema_version == 1")
        ops = caps.get("operations", [])
        methods = [op["method"] for op in ops]
        require(len(methods) == 13 + len(BOT_METHODS) and len(methods) == len(set(methods))
                and BOT_METHODS <= set(methods), f"incomplete or duplicate operations: {methods}")
        record_check("capabilities-catalog", operations=len(ops))

        node.init()
        node.start()
        node.create_network(run_dir)

        nodes_out = json.loads(node.cli("client", *node.client_args(), "nodes").stdout)
        require(len(nodes_out["nodes"]) == 1 and nodes_out["nodes"][0]["online"] is True, "local node must be online")
        record_check("client-nodes")

        run_ticket_checks(node, fake_codex, record_check, check_mcp=True)
        bid = exercise_bot(node)
        record_check("cli-bot-create-update-send-review-dismiss")

        mcp_req = "\n".join([
            json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "verify", "version": "1"}}}),
            json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
            json.dumps({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
                "name": "vibeface_bot_get", "arguments": {"bot_id": bid}}}),
        ]) + "\n"
        mcp_res = node.cli("mcp", *node.client_args(), input_text=mcp_req)
        lines = [json.loads(line) for line in mcp_res.stdout.splitlines() if line.strip()]
        tools_msg = next(m for m in lines if m.get("id") == 2)
        tools = tools_msg["result"]["tools"]
        require_mcp_catalog(tools)
        read = next(m for m in lines if m.get("id") == 3)["result"]
        require(not read["isError"] and read["structuredContent"]["bot"]["memory"] == "Prefer debug builds",
                "stdio MCP failed to read the CLI Bot")
        record_check("mcp-stdio-bots-and-tickets", tools=len(tools))

        report["status"] = "pass"
    except BaseException as error:
        report["status"] = "fail"
        report["checks"].append({"check": "failure", "status": "fail", "error_type": type(error).__name__, "message": str(error)})
        raise
    finally:
        if node is not None:
            node.stop()
        private_json(run_dir / "summary.json", report)
        print(json.dumps({"status": report["status"], "summary": str(run_dir / "summary.json")}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
