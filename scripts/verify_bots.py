"""Controlled Bot and ticket acceptance on two private Core processes."""

from __future__ import annotations

import json
import os
from pathlib import Path
import signal
import stat
import time

from verification_harness import wait_for_deadline
from verify_tickets import LinearNode, require


def rpc(node, method, **params):
    result = node.cli("call", "--data-dir", str(node.data_dir), "rpc",
                      json.dumps({"method": method, **params}), check=False)
    require(result.returncode == 0, f"{method} was refused")
    return json.loads(result.stdout)


def rpc_refused(node, method, **params):
    result = node.cli("call", "--data-dir", str(node.data_dir), "rpc",
                      json.dumps({"method": method, **params}), check=False)
    require(result.returncode != 0, f"{method} was unexpectedly accepted")
    return result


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
        configured = peer.cli("config", "--json", "--data-dir", str(peer.data_dir),
                              "set", "network.bind", f"127.0.0.1:{peer.port}", input_text="", check=False)
        require(configured.returncode == 0 and not json.loads(configured.stdout)["restart_required"],
                "could not isolate peer network.bind on a stopped Node")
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
        run_bot_work_checks(owner, peer, run_dir, record_check)
        run_killed_peer_check(owner, peer, run_dir, record_check)
    finally:
        peer.stop()


def run_killed_peer_check(owner: LinearNode, peer: LinearNode, run_dir: Path, record_check):
    """A killed Node that is shown online again accepts the very next dispatch."""
    if os.name != "posix":
        return
    owner.configure_fake_codex(run_dir / "bot-fixture")
    peer.configure_fake_codex(run_dir / "bot-fixture")
    executions = run_dir / "executions"
    before = len(executions.read_text().splitlines())

    def online():
        return any(n["device_id"] == peer.device_id and n["online"] for n in rpc(owner, "nodes")["nodes"])

    def dispatch(ref):
        return rpc(owner, "ticket_create", title="Restart check", prompt="compile the project",
                   cwd=str(owner.workspace), target_node=peer.device_id, agent="codex", call_ref=ref)

    def completed(ticket_id):
        return rpc(peer, "ticket_get", ticket_id=ticket_id).get("outcome") == "completed"

    wait_for_deadline("peer online before kill", online, timeout=50)
    first = dispatch("before-kill")["ticket_id"]
    wait_for_deadline("ticket before kill", lambda: completed(first), timeout=30)
    os.killpg(peer.process.pid, signal.SIGKILL)
    peer.process.wait(timeout=10)
    peer.stop()
    wait_for_deadline("killed peer shown offline", lambda: not online(), timeout=40)
    peer.start()
    wait_for_deadline("restarted peer shown online", online, timeout=40, interval=0.05)
    started = time.monotonic()
    second = dispatch("after-kill")["ticket_id"]
    elapsed = time.monotonic() - started
    require(elapsed < 8, f"dispatch after restart took {elapsed:.1f}s")
    require(dispatch("after-kill")["ticket_id"] == second, "repeated dispatch created another ticket")
    wait_for_deadline("ticket after restart", lambda: completed(second), timeout=30)
    require(len(executions.read_text().splitlines()) == before + 2, "ticket ran more than once")
    record_check("killed-peer-accepts-dispatch-once-online", seconds=round(elapsed, 2))


def bot_work_fixture(run_dir: Path) -> Path:
    binary = run_dir / "bot-work-fixture"
    binary.write_text("""#!/usr/bin/env python3
import json, sys, time
from pathlib import Path
prompt = sys.stdin.read()
root = Path(__file__).parent
if '--dangerously-bypass-approvals-and-sandbox' in sys.argv:
    if 'EXEC:SLEEP_FOR_CANCEL' in prompt:
        with (root / 'work-executions').open('a') as log:
            log.write('cancel-sleep\\n')
        print(json.dumps({'type': 'turn.started'}), flush=True)
        time.sleep(30)
        sys.exit(0)
    tag = prompt.split('EXEC:', 1)[1].split()[0] if 'EXEC:' in prompt else 'unknown'
    with (root / 'work-executions').open('a') as log:
        log.write(tag + '\\n')
    if tag == 'plan-fail-1':
        print(json.dumps({'type': 'item.completed', 'item': {'type': 'agent_message', 'text': 'step 1 failed'}}), flush=True)
        sys.exit(1)
    reply = f'controlled work ok: {tag}'
else:
    assert '--sandbox' in sys.argv and 'read-only' in sys.argv
    assert '--ephemeral' in sys.argv
    assert Path.cwd() != root / 'workspace'
    with (root / 'work-turns').open('a') as log:
        log.write('turn\\n')
    plans = {
        'work-model-only': json.dumps({'reply': 'Drafted without execution.', 'tickets': [
            {'title': 'Model only', 'prompt': 'EXEC:model-only'}]}),
        'work-two-pending': json.dumps({'reply': 'Two pending proposals.', 'tickets': [
            {'title': 'Task A', 'prompt': 'EXEC:task-a'},
            {'title': 'Task B', 'prompt': 'EXEC:task-b'}]}),
        'work-plain-confirm': 'Please choose which pending proposal to confirm.',
        'work-revise-draft': json.dumps({'reply': 'Revised proposal.', 'tickets': [
            {'title': 'Revised Task A', 'prompt': 'EXEC:revised-a'}]}),
        'work-plan-ok': json.dumps({'reply': 'Two-step plan.', 'tickets': [
            {'title': 'Step 1', 'prompt': 'EXEC:plan-step-1'},
            {'title': 'Step 2', 'prompt': 'EXEC:plan-step-2', 'depends_on': [1]}]}),
        'work-plan-fail': json.dumps({'reply': 'Failing two-step plan.', 'tickets': [
            {'title': 'Failing step', 'prompt': 'EXEC:plan-fail-1'},
            {'title': 'Blocked child', 'prompt': 'EXEC:plan-child-2', 'depends_on': [1]}]}),
        'work-automate-plan': json.dumps({'reply': 'Automated two-step plan.', 'tickets': [
            {'title': 'Auto step 1', 'prompt': 'EXEC:auto-step-1'},
            {'title': 'Auto step 2', 'prompt': 'EXEC:auto-step-2', 'depends_on': [1]}]}),
        'work-after-auto': json.dumps({'reply': 'Follow-up draft.', 'tickets': [
            {'title': 'After automate', 'prompt': 'EXEC:after-auto'}]}),
        'work-cancel-sleep': json.dumps({'reply': 'Starting cancellable task.', 'tickets': [
            {'title': 'Long running', 'prompt': 'EXEC:SLEEP_FOR_CANCEL'}]}),
    }
    matches = [(prompt.rfind(key), key) for key in plans if key in prompt]
    reply = plans[max(matches)[1]] if matches else 'acknowledged'
print(json.dumps({'type': 'item.completed', 'item': {'type': 'agent_message', 'text': reply}}))
""")
    binary.chmod(stat.S_IRWXU)
    return binary


def run_bot_work_checks(owner: LinearNode, peer: LinearNode, run_dir: Path, record_check):
    """Verify the Bot work contract with isolated Bots and separate fake-codex counters."""
    fixture = bot_work_fixture(run_dir)
    owner.configure_fake_codex(fixture)
    peer.configure_fake_codex(fixture)
    turns_file = run_dir / "work-turns"
    execs_file = run_dir / "work-executions"

    def turn_count() -> int:
        return len(turns_file.read_text().splitlines()) if turns_file.exists() else 0

    def executions() -> list[str]:
        return execs_file.read_text().splitlines() if execs_file.exists() else []

    def proposals_of(thread) -> list[dict]:
        return [p for m in thread["messages"] for p in m["proposals"]]

    def await_bot(node, bid, predicate, label="Bot work state"):
        def matches():
            value = rpc(node, "bot_get", bot_id=bid)
            return value if not value.get("pending") and predicate(value) else None
        return wait_for_deadline(label, matches, timeout=50)

    def create_bot(call_ref, name, *, bound=True):
        params = dict(call_ref=call_ref, name=name, instructions="work planner",
                      project="project-work", memory="work-contract", agent="codex",
                      cwd=str(owner.workspace) if bound else "")
        if bound:
            params["target_node"] = peer.device_id
        return rpc(owner, "bot_create", **params)

    # 1. Model output alone and phone import never execute.
    bot1 = create_bot("work-bot-review", "Work reviewer")
    bid1 = bot1["bot_id"]
    rpc(owner, "bot_send", bot_id=bid1, call_ref="model-only", content="work-model-only")
    await_bot(owner, bid1, lambda t: any(m["content"] == "Drafted without execution." for m in t["messages"]))
    require(executions() == [], "model output alone executed a ticket")

    turns_before_import = turn_count()
    imported_payload = dict(
        bot_id=bid1, call_ref="phone-import-1", content="imported task",
        reply=json.dumps({"reply": "Imported plan", "tickets": [{"title": "Imported", "prompt": "EXEC:imported"}]}),
    )
    imported = rpc(owner, "bot_import_turn", **imported_payload)
    require(imported["stored"] is True, "bot_import_turn did not store turn")
    require(rpc(owner, "bot_import_turn", **imported_payload)["stored"] is True, "bot_import_turn not idempotent")
    thread1 = rpc(owner, "bot_get", bot_id=bid1)
    imported_msgs = [m for m in thread1["messages"] if m.get("call_ref") == "phone-import-1"]
    require(imported_msgs and all(not m["proposals"] for m in imported_msgs),
            "phone import created executable proposals")
    require(turn_count() == turns_before_import and executions() == [],
            "phone import triggered inference or execution")
    record_check("bot-work-model-and-import-never-execute")

    # 2. Two pending proposals: plain chat confirmation never executes; dismiss, revise, confirm + idempotent retry.
    bot2 = create_bot("work-bot-chat", "Work chat")
    bid2, rev2 = bot2["bot_id"], bot2["revision"]
    rpc(owner, "bot_send", bot_id=bid2, call_ref="two-pending", content="work-two-pending", intent="ticket")
    t2 = await_bot(owner, bid2, lambda t: len(proposals_of(t)) == 2)
    p1, p2 = proposals_of(t2)
    require(p1["state"] == "pending" and p2["state"] == "pending" and executions() == [],
            "ticket intent without work executed proposals")

    rpc(owner, "bot_send", bot_id=bid2, call_ref="plain-confirm", content="work-plain-confirm", intent="chat")
    t2 = await_bot(owner, bid2, lambda t: any(
        m["content"] == "Please choose which pending proposal to confirm." for m in t["messages"]))
    require(all(p["state"] == "pending" for p in proposals_of(t2)) and executions() == [],
            "chat confirmation with two pending proposals executed work")

    rpc_refused(owner, "bot_send", bot_id=bid2, call_ref="ambiguous-confirm", content="确认派发",
                work={"kind": "confirm", "proposal_id": p1["proposal_id"], "revision": rev2})
    rpc(owner, "bot_decide", bot_id=bid2, call_ref="dismiss-p2", decision="dismiss",
        proposal_id=p2["proposal_id"])
    await_bot(owner, bid2, lambda t: any(
        p["proposal_id"] == p2["proposal_id"] and p["state"] == "dismissed" for p in proposals_of(t)))
    require(executions() == [], "dismiss executed work")

    rpc(owner, "bot_send", bot_id=bid2, call_ref="revise-p1", content="work-revise-draft", intent="chat",
        work={"kind": "revise", "proposal_id": p1["proposal_id"], "revision": rev2})
    t2 = await_bot(owner, bid2, lambda t: any(
        p["proposal_id"] == p1["proposal_id"] and p["state"] == "dismissed" for p in proposals_of(t))
        and any(p["state"] == "pending" and p["draft"]["title"] == "Revised Task A" for p in proposals_of(t)))
    p3 = next(p for p in proposals_of(t2) if p["state"] == "pending" and p["draft"]["title"] == "Revised Task A")
    require(executions() == [], "revise executed work")

    confirm_req = dict(bot_id=bid2, call_ref="confirm-p3", content="run revised task", intent="chat",
                       work={"kind": "confirm", "proposal_id": p3["proposal_id"], "revision": rev2})
    rpc(owner, "bot_send", **confirm_req)
    rpc(owner, "bot_send", **confirm_req)
    await_bot(owner, bid2, lambda t: any(
        p["proposal_id"] == p3["proposal_id"] and (p.get("ticket") or {}).get("outcome") == "completed"
        for p in proposals_of(t)))
    require(executions() == ["revised-a"], f"expected single revised execution, got {executions()}")
    record_check("bot-work-chat-two-pending-revise-confirm-idempotent")

    # 3. Dependent plan: first succeeds, second runs after success.
    bot3 = create_bot("work-bot-plan-ok", "Work plan ok")
    bid3, rev3 = bot3["bot_id"], bot3["revision"]
    rpc(owner, "bot_send", bot_id=bid3, call_ref="plan-ok", content="work-plan-ok", intent="ticket")
    t3 = await_bot(owner, bid3, lambda t: len(proposals_of(t)) == 2)
    s1, s2 = proposals_of(t3)
    require(s2["draft"].get("depends_on") == [1] and executions() == ["revised-a"],
            "plan dependencies missing or executed prematurely")
    run_ok_req = dict(bot_id=bid3, call_ref="run-plan-ok", content="run both steps", intent="chat",
                      work={"kind": "run_plan", "proposal_id": s1["proposal_id"], "revision": rev3})
    rpc(owner, "bot_send", **run_ok_req)
    rpc(owner, "bot_send", **run_ok_req)
    await_bot(owner, bid3, lambda t: sum(
        (p.get("ticket") or {}).get("outcome") == "completed" for p in proposals_of(t)) == 2)
    require(executions() == ["revised-a", "plan-step-1", "plan-step-2"],
            f"plan did not run step 1 then step 2: {executions()}")
    record_check("bot-work-plan-first-success-second")

    # 4. Dependent plan: failure stops child.
    bot4 = create_bot("work-bot-plan-fail", "Work plan fail")
    bid4, rev4 = bot4["bot_id"], bot4["revision"]
    rpc(owner, "bot_send", bot_id=bid4, call_ref="plan-fail", content="work-plan-fail", intent="ticket")
    t4 = await_bot(owner, bid4, lambda t: len(proposals_of(t)) == 2)
    f1, f2 = proposals_of(t4)
    rpc(owner, "bot_send", bot_id=bid4, call_ref="run-plan-fail", content="run failing plan", intent="chat",
        work={"kind": "run_plan", "proposal_id": f1["proposal_id"], "revision": rev4})
    t4 = await_bot(owner, bid4, lambda t: any(
        p["proposal_id"] == f1["proposal_id"] and (p.get("ticket") or {}).get("outcome") == "failed"
        for p in proposals_of(t)))
    child = next(p for p in proposals_of(t4) if p["proposal_id"] == f2["proposal_id"])
    require(not child.get("ticket_id") and executions() == ["revised-a", "plan-step-1", "plan-step-2", "plan-fail-1"],
            f"failed parent did not stop child: {executions()}")
    record_check("bot-work-plan-failure-stops-child")

    # 5. Automate one-shot explicit authorization + cancel open ticket + unbound/target mismatch blocks.
    bot5 = create_bot("work-bot-auto", "Work automate")
    bid5, rev5 = bot5["bot_id"], bot5["revision"]
    rpc_refused(owner, "bot_send", bot_id=bid5, call_ref="auto-chat-refused", content="work-automate-plan",
                intent="chat", work={"kind": "automate", "revision": rev5})
    auto_req = dict(bot_id=bid5, call_ref="auto-plan", content="work-automate-plan", intent="ticket",
                    work={"kind": "automate", "revision": rev5})
    rpc(owner, "bot_send", **auto_req)
    rpc(owner, "bot_send", **auto_req)
    await_bot(owner, bid5, lambda t: sum(
        (p.get("ticket") or {}).get("outcome") == "completed" for p in proposals_of(t)) == 2)
    require(executions() == ["revised-a", "plan-step-1", "plan-step-2", "plan-fail-1", "auto-step-1", "auto-step-2"],
            f"automate plan did not execute once in order: {executions()}")

    rpc(owner, "bot_send", bot_id=bid5, call_ref="after-auto", content="work-after-auto", intent="ticket")
    t5 = await_bot(owner, bid5, lambda t: any(
        p["state"] == "pending" and p["draft"]["title"] == "After automate" for p in proposals_of(t)))
    after_p = next(p for p in proposals_of(t5) if p["draft"]["title"] == "After automate")
    require(executions() == ["revised-a", "plan-step-1", "plan-step-2", "plan-fail-1", "auto-step-1", "auto-step-2"],
            "automate authorization persisted past one-shot turn")

    rpc(owner, "bot_send", bot_id=bid5, call_ref="start-cancel", content="work-cancel-sleep", intent="ticket",
        work={"kind": "automate", "revision": rev5})
    t5 = await_bot(owner, bid5, lambda t: any(
        p["draft"]["title"] == "Long running" and (p.get("ticket") or {}).get("state") == "open" for p in proposals_of(t)))
    cancel_tid = next(p["ticket_id"] for p in proposals_of(t5) if p["draft"]["title"] == "Long running")
    rpc(owner, "bot_send", bot_id=bid5, call_ref="cancel-open", content="stop long task", intent="chat",
        work={"kind": "cancel", "ticket_id": cancel_tid, "revision": rev5})
    wait_for_deadline("Bot work cancel terminal", lambda: (
        rpc(owner, "ticket_get", ticket_id=cancel_tid)["state"] == "cancelled"), timeout=30)

    unbound = create_bot("work-bot-unbound", "Work unbound", bound=False)
    execs_before_blocks = executions()
    rpc_refused(owner, "bot_send", bot_id=unbound["bot_id"], call_ref="unbound-auto",
                content="work-after-auto", intent="ticket",
                work={"kind": "automate", "revision": unbound["revision"]})
    rpc(owner, "bot_update", bot_id=bid5, revision=rev5, call_ref="rebind-bot5",
        name=bot5["name"], instructions=bot5["instructions"], memory=bot5["memory"],
        project=bot5["project"], agent=bot5["agent"], target_node=owner.device_id, cwd=bot5["cwd"])
    rpc_refused(owner, "bot_send", bot_id=bid5, call_ref="stale-auto", content="work-after-auto",
                intent="ticket", work={"kind": "automate", "revision": rev5})
    rpc_refused(owner, "bot_send", bot_id=bid5, call_ref="stale-confirm", content="confirm stale",
                intent="chat", work={"kind": "confirm", "proposal_id": after_p["proposal_id"], "revision": rev5})
    require(executions() == execs_before_blocks, "blocked work calls unexpectedly executed a ticket")
    owner.verify_linear_log()
    peer.verify_linear_log()
    record_check("bot-work-automate-cancel-and-target-mismatch-blocks")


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
