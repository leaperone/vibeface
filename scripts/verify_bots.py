"""Controlled Bot and ticket acceptance on two private Core processes."""

from __future__ import annotations

import json
import os
from pathlib import Path
import stat

from verification_harness import wait_for_deadline
from verify_tickets import LinearNode, require


def rpc(node, method, **params):
    result = node.cli("call", "--data-dir", str(node.data_dir), "rpc",
                      json.dumps({"method": method, **params}), check=False)
    require(result.returncode == 0, f"{method} was refused")
    return json.loads(result.stdout)


def manager_call(owner, *args):
    response = owner.cli("client", *owner.client_args(), *args, input_text="", check=False)
    require(response.returncode == 0, f"manager command {args[0]} failed")
    return json.loads(response.stdout)


def invite(owner, path):
    receipt = manager_call(owner, "invite", "--secret-output", str(path))
    require(receipt["secret_saved"] and "link" not in receipt, "invitation escaped private output")
    require(path.is_file() and not path.stat().st_mode & 0o077, "invite file is not private")


def approve(owner, device_id, code, root, *, join_id):
    """Select exactly this device. Never accept the next item in a pending queue."""
    def matching():
        matches = [r for r in manager_call(owner, "requests") if r["device_id"] == device_id]
        require(len(matches) <= 1, "ambiguous join request")
        return matches[0] if matches else None

    request = wait_for_deadline("named join request", matching, timeout=45, interval=0.5)
    require(request["join_id"] == join_id, "manager and joining device disagree on the request")
    challenge = manager_call(owner, "confirm-join", request["join_id"])
    require(challenge["device_id"] == device_id and challenge["status"] == "confirming",
            "manager confirmed a different join")
    actual = wait_for_deadline("independent device verification code", code, timeout=45, interval=0.5)
    require(len(actual) == 6 and actual.isdecimal(), "missing short code on joining device")
    pending = matching()
    for receipt in (challenge, pending):
        require(not {"code", "admin_nonce", "joiner_nonce", "commit", "secret", "link"}.intersection(receipt),
                "manager approval receipt contains confirmation material")
    incorrect = root / "incorrect-code"
    fd = os.open(incorrect, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w") as out:
        out.write(("0" if actual[0] != "0" else "1") + actual[1:] + "\n")
    try:
        mismatch = owner.cli("client", *owner.client_args(), "approve", request["join_id"],
                             "--code-file", str(incorrect), input_text="", check=False)
        require(mismatch.returncode != 0 and not mismatch.stdout and actual not in mismatch.stderr and
                json.loads(mismatch.stderr)["error"]["code"] == "code_mismatch",
                "mismatched code was accepted or printed")
    finally:
        incorrect.unlink(missing_ok=True)
    code_file = root / "code"
    fd = os.open(code_file, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w") as out:
        out.write(actual + "\n")
    try:
        result = manager_call(owner, "approve", request["join_id"], "--code-file", str(code_file))
        require(result["status"] == "joined", "matching codes did not yield membership")
    finally:
        code_file.unlink(missing_ok=True)


def pair(owner, peer):
    """Pair using only JSON, private files and stdin, with no terminal or browser."""
    folder = peer.data_dir.parent
    link = folder / "node-invite"
    invite(owner, link)
    try:
        checked = peer.cli("client", "--data-dir", str(peer.data_dir), "--json", "node-join-check", "-",
                           input_text=link.read_text(), check=False)
        require(checked.returncode == 0 and json.loads(checked.stdout)["invite"] == "open",
                "the invite was not available to this Node")
        started = peer.cli("join", "--data-dir", str(peer.data_dir), "--name", peer.name,
                           "--json", "--no-wait", "-", input_text=link.read_text(), check=False)
        require(started.returncode == 0, "joining Node refused admission")
        receipt = json.loads(started.stdout)
        require(receipt["status"] in {"waiting", "confirming"} and receipt["device_id"] == peer.device_id,
                "unexpected join receipt")
    finally:
        link.unlink(missing_ok=True)

    def status():
        output = peer.cli("client", "--data-dir", str(peer.data_dir), "--json",
                          "node-join-status", input_text="", check=False)
        require(output.returncode == 0, "could not read the original join")
        snapshot = json.loads(output.stdout)
        require(snapshot["status"] not in {"failed", "cancelled"}, "Node reported failed enrollment")
        return snapshot

    def protected_code():
        path = folder / "joining-code"
        result = peer.cli("client", "--data-dir", str(peer.data_dir), "--json", "node-join-status",
                          "--code-output", str(path), input_text="", check=False)
        require(result.returncode == 0, "could not read confirmation status")
        snapshot = json.loads(result.stdout)
        require("code" not in snapshot, "protected code leaked in response")
        if not snapshot.get("code_saved"):
            return None
        require(path.is_file() and not path.stat().st_mode & 0o077, "unsafe confirmation code file")
        try:
            return path.read_text().strip()
        finally:
            path.unlink(missing_ok=True)

    approve(owner, peer.device_id, protected_code, folder, join_id=receipt["join_id"])
    wait_for_deadline("joined status", lambda: status()["status"] == "joined", timeout=40)
    peer.network_id = owner.network_id


def bot_fixture(run_dir: Path) -> Path:
    binary = run_dir / "bot-fixture"
    binary.write_text("""#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
prompt = sys.stdin.read()
root = Path(__file__).parent
if '--dangerously-bypass-approvals-and-sandbox' in sys.argv:
    with (root / 'executions').open('a') as log:
        log.write('ticket\\n')
    reply = 'controlled build succeeded'
else:
    assert '--sandbox' in sys.argv and 'read-only' in sys.argv
    assert '--ephemeral' in sys.argv
    assert Path.cwd() != root / 'workspace'
    with (root / 'turns').open('a') as log:
        log.write('turn\\n')
    assert 'blue-harbor' in prompt and 'technical reviewer' in prompt and 'project-alpine' in prompt
    if 'ask-for-result' in prompt:
        assert 'controlled build succeeded' in prompt
        reply = 'I can see the completed build.'
    elif 'ask-for-work' in prompt:
        reply = json.dumps({'reply': 'Please review this build.', 'tickets': [
            {'title': 'Build', 'prompt': 'compile the project'}]})
    else:
        reply = 'I remember blue-harbor.'
print(json.dumps({'type': 'item.completed', 'item': {'type': 'agent_message', 'text': reply}}))
""")
    binary.chmod(stat.S_IRWXU)
    return binary


def run_bot_checks(owner: LinearNode, run_dir: Path, record_check):
    peer = LinearNode(run_dir, "peer", owner.binary, owner.core_binary, owner.workspace,
                      extra_init_args=["--root", str(owner.workspace)], ports=owner.ports)
    fixture = bot_fixture(run_dir)
    owner.configure_fake_codex(fixture)
    try:
        peer.init()
        peer.start()
        pair(owner, peer)
        peer.configure_fake_codex(fixture)
        record_check("two-member-network")

        create = dict(call_ref="create-bot", name="Build helper", instructions="technical reviewer",
                      project="project-alpine", memory="blue-harbor", cwd=str(owner.workspace),
                      target_node=peer.device_id, agent="codex")
        profile = rpc(owner, "bot_create", **create)
        bid = profile["bot_id"]
        require(rpc(owner, "bot_create", **create)["bot_id"] == bid, "duplicate Bot")
        require(not (run_dir / "turns").exists(), "creation started inference")

        def read(node):
            return rpc(node, "bot_get", bot_id=bid)

        def await_thread(node, predicate):
            def matches():
                value = read(node)
                return value if predicate(value) else None
            return wait_for_deadline("Bot projection", matches, timeout=50)

        wait_for_deadline("signed Bot replication", lambda: any(
            b["bot_id"] == bid for b in rpc(peer, "bot_list")["bots"]), timeout=50)
        require(read(peer)["bot"]["memory"] == "blue-harbor", "Bot memory missing on peer")
        # Membership can be established before the first address exchange. Wait for actual sync.
        missing = rpc(owner, "ticket_list", target_node=peer.device_id, call_ref="not-dispatched")
        require(missing == {"tickets": []}, "remote target did not confirm missing receipt")
        record_check("remote-receipt-after-sync")
        message = dict(bot_id=bid, call_ref="say-hello", content="hello")
        rpc(peer, "bot_send", **message)
        rpc(peer, "bot_send", **message)
        await_thread(owner, lambda t: any(m["content"] == "I remember blue-harbor." for m in t["messages"]))
        require((run_dir / "turns").read_text().splitlines() == ["turn"], "duplicated inference")
        require(not (run_dir / "executions").exists(), "ordinary chat ran a task")
        record_check("remote-bot-context-no-replay")

        rpc(owner, "bot_send", bot_id=bid, call_ref="request-build", content="ask-for-work")
        thread = await_thread(peer, lambda t: any(m["proposals"] for m in t["messages"]))
        proposed = next(p for m in thread["messages"] for p in m["proposals"])
        require(proposed["state"] == "pending" and not (run_dir / "executions").exists(),
                "unreviewed proposal started a task")
        draft = dict(proposed["draft"], target_node=peer.device_id, cwd=str(owner.workspace), agent="codex")
        isolated = owner.cli("call", "--data-dir", str(owner.data_dir), "rpc", json.dumps({
            **draft, "method": "ticket_create", "call_ref": "isolation-required", "isolation": "worktree",
        }), check=False)
        require(isolated.returncode != 0 and not rpc(owner, "ticket_list", target_node=peer.device_id,
                                                     call_ref="isolation-required")["tickets"],
                "a request requiring worktree isolation ran in the original directory")
        # A definite refusal is safe to correct. No receipt is created at the target.
        invalid = owner.cli("ticket", *owner.client_args(), "create", "--title", "check", "--prompt", "build",
                            "--target-node", peer.device_id, "--cwd", str(run_dir), "--agent", "codex",
                            "--call-ref", "invalid-root", input_text="", check=False)
        require(invalid.returncode != 0 and not invalid.stdout and
                json.loads(invalid.stderr)["error"]["code"] == "request_refused",
                "a definite remote directory refusal was classified as an uncertain write")
        require(not rpc(owner, "ticket_list", target_node=peer.device_id, call_ref="invalid-root")["tickets"],
                "rejected directory produced a receipt")
        record_check("remote-refusal-before-execution")
        collision = owner.cli("call", "--data-dir", str(owner.data_dir), "rpc", json.dumps({
            **draft, "method": "ticket_create", "call_ref": "dispatch-" + proposed["proposal_id"],
        }), check=False)
        require(collision.returncode != 0 and not (run_dir / "executions").exists(),
                "a direct ticket could claim the pending proposal's receipt")
        decide = dict(bot_id=bid, call_ref="confirm-build", proposal_id=proposed["proposal_id"],
                      decision="dispatch", draft=draft)
        rpc(peer, "bot_decide", **decide)
        rpc(owner, "bot_decide", **decide)

        def completed(t):
            return any((p.get("ticket") or {}).get("outcome") == "completed"
                       for m in t["messages"] for p in m["proposals"])

        result = await_thread(owner, completed)
        ticket = next(p["ticket"] for m in result["messages"] for p in m["proposals"] if p.get("ticket"))
        require(ticket["target_node"] == peer.device_id, "wrong target")
        tid = ticket["ticket_id"]
        checked = owner.cli("ticket", *owner.client_args(), "list", "--target-node", peer.device_id,
                            "--call-ref", ticket["call_ref"], input_text="", check=False)
        require(checked.returncode == 0 and [t["ticket_id"] for t in json.loads(checked.stdout)["tickets"]] == [tid],
                "CLI did not reconcile the original ticket receipt")
        require(rpc(owner, "ticket_get", ticket_id=tid)["result_text"] == "controlled build succeeded",
                "missing terminal result")
        require(rpc(owner, "ticket_logs", ticket_id=tid)["lines"], "ticket logs unavailable")
        require(not (owner.data_dir / "ticket-logs" / f"{tid}.jsonl").exists(), "logs copied to Bot host")
        await_thread(peer, completed)
        owner.stop()
        rpc(peer, "bot_send", bot_id=bid, call_ref="offline-question", content="ask-for-result")
        await_thread(peer, lambda t: any(m["content"] == "I can see the completed build." for m in t["messages"]))
        record_check("replica-continues-while-origin-is-offline")
        owner.start()
        await_thread(owner, lambda t: completed(t) and any(m.get("call_ref") == "offline-question" for m in t["messages"]))
        rpc(owner, "bot_send", bot_id=bid, call_ref="result-question", content="ask-for-result")
        await_thread(peer, lambda t: sum(m["content"] == "I can see the completed build." for m in t["messages"]) == 2)
        require((run_dir / "executions").read_text().splitlines() == ["ticket"], "task replayed")
        require(len((run_dir / "turns").read_text().splitlines()) == 4, "turn replayed")
        owner.verify_linear_log()
        peer.verify_linear_log()
        record_check("approved-remote-ticket-restart-and-follow-up")
    finally:
        peer.stop()


def run_discovery_checks(binary, core_binary, workspace, run_dir, record_check):
    """Exercise the installed CLI discovery controls without any public bootstrap or model."""
    ports = set()
    network = "fixture-" + os.urandom(8).hex()
    nodes = [LinearNode(run_dir, name, binary, core_binary, workspace, ports=ports,
                        extra_init_args=["--mesh-network", network, "--no-web"])
             for name in ("source", "replica")]
    a, b = nodes

    def mesh(node, *args):
        result = node.cli("mesh", "--data-dir", str(node.data_dir), *args, input_text="", check=False)
        require(result.returncode == 0, f"mesh {args[0]} failed")
        return json.loads(result.stdout)

    def knows(node, peer):
        return any(r["online"] and r["record"]["device_id"] == peer.device_id
                   for r in mesh(node, "records", "--json")["records"])

    try:
        for node in nodes:
            node.init()
            for key, value in (("network.bind", f"127.0.0.1:{node.port}"),
                               ("network.mesh.allow_private", "true")):
                configured = node.cli("config", "--json", "--data-dir", str(node.data_dir),
                                      "set", key, value, input_text="", check=False)
                require(configured.returncode == 0 and not json.loads(configured.stdout)["restart_required"],
                        f"could not isolate {key} on a stopped Node")
            node.start()
            status = mesh(node, "status", "--json")
            require(status["enabled"] and status["network"] == network and not status["bootstrap"],
                    "private mesh unexpectedly selected an outside bootstrap")
        address = mesh(a, "share", "--json")["link"]
        added = mesh(b, "bootstrap", "--json", "add", address)
        require(added["running"] and added["bootstrap"] == [address], "live bootstrap was not saved")
        wait_for_deadline("mutual discovery over loopback", lambda: knows(a, b) and knows(b, a), timeout=90)
        record_check("private-mesh-live-bootstrap-and-discovery")
        b.stop()
        b.start()
        require(mesh(b, "status", "--json")["bootstrap"] == [address], "bootstrap lost on restart")
        removed = mesh(b, "bootstrap", "--json", "remove", a.device_id)
        require(removed["running"] and removed["bootstrap"] == [], "bootstrap removal ignored")
        a.url = f"http://127.0.0.1:{a.local_port}"
        a.create_network(run_dir)
        require([n["device_id"] for n in rpc(a, "nodes")["nodes"]] == [a.device_id],
                "discovery alone granted personal membership")
        pair(a, b)
        require({n["device_id"] for n in rpc(a, "nodes")["nodes"]} == {a.device_id, b.device_id},
                "approved membership missing after discovery")
        record_check("restart-remove-and-explicit-join-without-web")
    finally:
        for node in reversed(nodes):
            node.stop()
