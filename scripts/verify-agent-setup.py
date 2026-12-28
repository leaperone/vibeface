#!/usr/bin/env python3
"""Exercise the packaged POSIX installer and public CLI with fresh, private identities.

Only the release HTTP responses are fixtures. Build the CLI, Core, and Web from a
clean checkout first. No user profile, public gateway, model, or service is used.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True

import release_archive
import release_assembly
import release_context
from verification_harness import private_json, reserve_loopback_port, stream_sha256, wait_for_deadline
from verify_tickets import LinearNode, require
from verify_bots import approve, invite, manager_call, pair, rpc


ROOT = Path(__file__).resolve().parents[1]
TARGETS = {
    ("Darwin", "arm64"): "aarch64-apple-darwin",
    ("Linux", "x86_64"): "x86_64-unknown-linux-gnu",
    ("Linux", "aarch64"): "aarch64-unknown-linux-gnu",
}


def staging(root, cli, core):
    target = TARGETS[(platform.system(), platform.machine())]
    info = release_context.identity("cli")
    package = root / f"vibeface-{info['version']}-{target}"
    release_assembly.stage_node_binaries(package, target, cli, core)
    archive = root / (package.name + ".tar.gz")
    release_assembly.archive_local_node(package, target, release_assembly.prepare_node_web(), archive)
    checksum = archive.with_name(archive.name + ".sha256")
    manifest = dict(info, schema=1, contracts=release_context.contracts(), assets=[
        {"name": file.name, "size": file.stat().st_size, "sha256": stream_sha256(file)}
        for file in (archive, checksum)
    ], dependencies={})
    for component in ("core", "app"):
        pin = release_context.identity(component)
        payload = json.dumps(pin, sort_keys=True).encode("utf-8")
        manifest["dependencies"][component] = {
            **{field: pin[field] for field in ("version", "source_commit", "tag")},
            "manifest_sha256": hashlib.sha256(payload).hexdigest(),
        }
    release_archive.write_json(root / "release.json", manifest)
    release_archive.write_json(root / "refs.json", [{"ref": "refs/tags/" + info["tag"]}])
    release_archive.write_json(root / "tag.json", {
        "tag_name": info["tag"], "draft": False, "prerelease": info["channel"] != "stable",
    })
    release_archive.write_json(root / "commit.json", {"sha": info["source_commit"]})
    mock = root / "transport"
    mock.mkdir()
    curl = mock / "curl"
    curl.write_text("""#!/usr/bin/env python3
from pathlib import Path
import shutil,sys
args = sys.argv[1:]
url = args[-1]
source = Path(__file__).resolve().parents[1]
if '/git/matching-refs/' in url: name = 'refs.json'
elif '/releases/tags/' in url: name = 'tag.json'
elif '/commits/' in url: name = 'commit.json'
elif '/releases/download/' in url: name = url.rsplit('/',1)[1]
else: raise SystemExit(22)
dest = args[args.index('-o' if '-o' in args else '--output')+1]
shutil.copyfile(source / name, dest)
if '-w' in args: print('200',end='')
""")
    curl.chmod(0o700)
    return info, mock, archive


def install(root, cli, core):
    info, mock, archive = staging(root, cli, core)
    folder, commands = root / "installed release", root / "command path"
    command = ["bash", str(ROOT / "install.sh"), "--json", "--channel", info["channel"],
               "--install-root", str(folder), "--bin-dir", str(commands)]
    env = dict(os.environ, PATH=f"{mock}{os.pathsep}{os.environ['PATH']}")
    result = subprocess.run(command, stdin=subprocess.DEVNULL, capture_output=True, env=env, timeout=180)
    require(result.returncode == 0, "installer rejected the locally sealed bundle")
    receipt = json.loads(result.stdout)
    require(receipt["status"] == "installed" and receipt["version"] == info["version"], "invalid install receipt")
    entry = Path(receipt["cli"])
    require(entry.is_absolute() and entry.samefile(commands / "vibeface"), "wrong installed CLI")
    require(receipt["next_command"] == [str(entry), "init", "--json"], "invalid unattended next command")
    capabilities = subprocess.run([entry, "client", "--json", "capabilities"], stdin=subprocess.DEVNULL,
                                  capture_output=True, timeout=30)
    require(capabilities.returncode == 0, "installed CLI cannot describe its capabilities")
    contract = json.loads(capabilities.stdout)["onboarding"]
    required = {
        "init", "serve", "node_status", "config_set", "mesh_status", "mesh_share", "mesh_records",
        "mesh_bootstrap_add", "mesh_bootstrap_remove", "client_status", "create_network", "identity_plan",
        "node_invite", "client_invite", "node_join", "node_join_check", "node_join_status",
        "node_join_cancel", "client_enroll", "discard_enrollment", "withdraw_enrollment", "list_requests",
        "reject_join", "confirm_join", "approve_join",
    }
    require(contract["non_interactive"] and required <= {item["name"] for item in contract["commands"]},
            "installed CLI cannot discover unattended setup")
    require(stream_sha256(entry) == stream_sha256(cli), "installed CLI bytes differ")
    installed_core = entry.resolve().with_name("vibeface-core")
    require(stream_sha256(installed_core) == stream_sha256(core), "installed Core bytes differ")
    duplicate = subprocess.run(command, stdin=subprocess.DEVNULL, capture_output=True, env=env, timeout=60)
    require(duplicate.returncode != 0 and not duplicate.stdout and json.loads(duplicate.stderr)["status"] != "installed",
            "occupied installation did not fail safely")
    return entry, installed_core, info, archive


class InstalledNode(LinearNode):
    def env(self):
        # The installed launcher must resolve its own Core and Web assets.
        return {key: value for key, value in os.environ.items() if not key.startswith("VIBEFACE_")}

    def client_args(self):
        return ["--data-dir", str(self.data_dir), "--client-dir", str(self.client_dir),
                "--passphrase-file", str(self.passphrase_file), "--json"]

    def init(self):
        private_line(self.passphrase_file, self.passphrase)
        args = ["init", "--json", "--data-dir", str(self.data_dir), "--listen", f"127.0.0.1:{self.port}",
                "--local-listen", f"127.0.0.1:{self.local_port}", "--root", str(self.workspace), "--no-mesh",
                *self.extra_init_args]
        result = self.cli(*args, input_text="", check=False)
        require(result.returncode == 0 and json.loads(result.stdout)["disposition"] == "initialized",
                "unattended init failed")
        self.initial_device = json.loads(result.stdout)["device_id"]
        identity = stream_sha256(self.data_dir / "identity.json")
        config = stream_sha256(self.data_dir / "config.json")
        repeated = self.cli(*args, input_text="", check=False)
        require(stream_sha256(self.data_dir / "identity.json") == identity, "init replaced an identity")
        require(stream_sha256(self.data_dir / "config.json") == config, "init changed saved configuration")
        require(repeated.returncode == 0 and json.loads(repeated.stdout)["disposition"] == "already_initialized",
                "repeat init did not identify the existing Node")
        require(json.loads(repeated.stdout)["device_id"] == self.initial_device, "init receipt changed identity")
        if "--no-web" in self.extra_init_args:
            self.url = f"http://127.0.0.1:{self.local_port}"


def private_line(path, text):
    fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    with os.fdopen(fd, "w") as handle:
        handle.write(text + "\n")


def enroll_client(owner, root):
    folder = root / "agent-client"
    password = root / "client-password"
    link = root / "client-invitation"
    private_line(password, secrets.token_urlsafe(32))
    common = ["client", "--client-dir", str(folder), "--passphrase-file", str(password),
              "--data-dir", str(root / "no-local-node"), "--json"]

    def enroll(*args, secret=""):
        result = owner.cli(*common, *args, input_text=secret, check=False)
        require(result.returncode == 0, "headless client enrollment failed")
        return json.loads(result.stdout)

    def begin():
        invite(owner, link)
        try:
            request = enroll("--url", owner.url, "enroll", "--name", "agent-client",
                             "--no-wait", "-", secret=link.read_text())
            require(request["status"] == "waiting", "client did not enter pending state")
            return request
        finally:
            link.unlink(missing_ok=True)

    first = begin()
    active = owner.cli(*common, "discard-enrollment", input_text="", check=False)
    require(active.returncode != 0 and not active.stdout, "discard erased a pending request")
    withdrawn = enroll("withdraw-enrollment")
    require(withdrawn["status"] == "withdrawn" and withdrawn["join_id"] == first["join_id"],
            "client did not withdraw the original request")
    require(enroll("discard-enrollment")["discarded"], "could not remove the withdrawn request")
    second = begin()
    rejection = manager_call(owner, "approve", second["join_id"], "--reject")
    require(rejection["status"] == "rejected", "manager rejection did not take effect")
    refused = owner.cli(*common, "enroll", "--resume", "--no-wait", input_text="", check=False)
    require(refused.returncode != 0 and not refused.stdout, "rejected client was admitted")
    error = json.loads(refused.stderr)["error"]
    require(error["code"] == "enrollment_ended" and error["status"] == "rejected"
            and error["join_id"] == second["join_id"], "rejection was not machine-readable")
    require(enroll("discard-enrollment")["discarded"], "could not remove the rejected request")
    request = begin()
    require(request["client_id"] == second["client_id"] == first["client_id"]
            and len({r["join_id"] for r in (first, second, request)}) == 3,
            "a new invitation must keep the client identity and change only the request")
    print("PASS withdrawal, rejection, pending-request protection and client identity reuse", flush=True)

    def resume(*args):
        snapshot = enroll("enroll", "--resume", "--no-wait", *args)
        require(snapshot["client_id"] == request["client_id"] and snapshot["join_id"] == request["join_id"],
                "resuming enrollment changed the client or request ID")
        return snapshot

    def protected_code():
        path = root / "client-code"
        receipt = resume("--code-output", str(path))
        require("code" not in receipt, "client confirmation code leaked into its receipt")
        if not receipt.get("code_saved"):
            return None
        try:
            require(path.is_file() and not path.stat().st_mode & 0o077, "unsafe client code permissions")
            return path.read_text().strip()
        finally:
            path.unlink(missing_ok=True)

    approve(owner, request["client_id"], protected_code, root, join_id=request["join_id"])
    joined = wait_for_deadline("completed client enrollment",
                               lambda: state if (state := resume())["joined"] else None, timeout=30)
    require(joined["network_id"] == owner.network_id, "client joined a different network")
    status = enroll("status")
    require(status["principal"]["network_id"] == owner.network_id and not status["principal"]["can_manage"],
            "enrolled client lacks the expected restricted access")
    listed = owner.cli("bot", *common[1:], "list", input_text="", check=False)
    require(listed.returncode == 0 and json.loads(listed.stdout)["bots"] == [], "Bot API not available after joining")
    require(not (root / "no-local-node").exists(), "enrollment unexpectedly initialized a local Node")
    print("PASS first-time headless client enrollment, resume and restricted access", flush=True)


def exercise_network(root, entry, core, *, headless=False, loopback_only=False):
    workspace = root / "workspace"
    workspace.mkdir()
    ports = set()
    options = ["--no-web"] if headless else []
    owner, joining = [InstalledNode(root, name, entry, core, workspace, ports=ports, extra_init_args=options)
                      for name in ("owner", "joining")]
    if headless:
        address = f"127.0.0.1:{reserve_loopback_port(protocols=('tcp',), assigned=ports)}"
        relay_url = "http://" + address
        owner.extra_init_args = [*options, "--relay-listen", address, "--relay-url", relay_url]
        joining.extra_init_args = [*options, "--relay", relay_url]
    else:
        # Core expands bare commands outside PATH and normalizes the default model on first save.
        command = root.parent / "profile" / ".local" / "bin" / "vf-setup-fixture"
        command.parent.mkdir(parents=True)
        command.write_text("#!/bin/sh\nexit 1\n")
        command.chmod(0o700)
        owner.extra_init_args = ["--manager", "codex", "--workspace", str(workspace), "--model", "auto",
                                 "--bin", "codex=" + command.name]
    try:
        for node in (owner, joining):
            node.init()
            if not headless and node is owner:
                config = json.loads((node.data_dir / "config.json").read_bytes())
                require(config["manager"]["model"] == "" and Path(config["bins"]["codex"]) == command,
                        "fixture did not exercise default model and executable resolution")
                conflict = node.cli("init", "--json", "--data-dir", str(node.data_dir),
                                    "--bin", "codex=" + str(workspace / command.name), input_text="", check=False)
                require(conflict.returncode != 0 and json.loads(conflict.stderr)["error"]["code"] == "init_config_conflict",
                        "same basename from another directory must not match")
                print("PASS repeatable default model and discovered program, conflicting path rejected", flush=True)
            if headless or loopback_only:
                configured = node.cli("config", "--json", "--data-dir", str(node.data_dir),
                                      "set", "network.bind", f"127.0.0.1:{node.port}", input_text="")
                require(not json.loads(configured.stdout)["restart_required"], "unexpected active Node")
            node.start()
            status = json.loads(node.cli("status", "--json", "--data-dir", str(node.data_dir), input_text="").stdout)
            require(status["status"] == "running" and status["device_id"] == node.initial_device == node.device_id,
                    "installed Node does not match its initialization receipt")
            if headless:
                with socket.socket() as probe:
                    probe.settimeout(1)
                    require(probe.connect_ex(("127.0.0.1", node.port)) != 0, "headless mode opened a Web port")
        require(owner.device_id and joining.device_id and owner.device_id != joining.device_id,
                "expected two independent device identities")
        print("PASS headless initialization and stable device identities", flush=True)
        recovery = root / "recovery.json"
        password = root / "recovery-password"
        private_line(password, secrets.token_urlsafe(32))
        missing = owner.cli("client", "--data-dir", str(owner.data_dir), "--client-dir", str(owner.client_dir),
                            "--json", "create-network", "--recovery-file", str(recovery), "--recovery-password-file",
                            str(password), input_text="", check=False)
        require(missing.returncode != 0 and not missing.stdout and json.loads(missing.stderr)["error"]["code"]
                == "missing_passphrase" and not recovery.exists(), "missing password did not fail closed")
        created = owner.cli("client", *owner.client_args(), "create-network",
                            "--recovery-file", str(recovery), "--recovery-password-file", str(password),
                            "--name", "manager", "--node-name", "owner", input_text="", check=False)
        require(created.returncode == 0, "noninteractive network creation failed")
        response = json.loads(created.stdout)
        owner.network_id = response["network_id"]
        require(response["state"] == "applied" and recovery.is_file() and not recovery.stat().st_mode & 0o077
                and response["backup_sha256"] == stream_sha256(recovery), "recovery backup not verified")
        repeat = owner.cli("client", *owner.client_args(), "create-network",
                           "--recovery-file", str(recovery), "--recovery-password-file", str(password),
                           "--name", "manager", "--node-name", "owner", input_text="", check=False)
        require(repeat.returncode != 0 and not repeat.stdout and json.loads(repeat.stderr)["ok"] is False,
                "duplicate network creation did not fail closed")
        require(response["backup_sha256"] == stream_sha256(recovery) and
                json.loads(owner.cli("client", *owner.client_args(), "status").stdout)["principal"]["network_id"]
                == owner.network_id, "repeat creation changed the backup or network")
        print("PASS private client and recovery files and network creation", flush=True)
        pair(owner, joining)
        for node in (owner, joining):
            members = {n["device_id"] for n in rpc(node, "nodes")["nodes"]}
            require(members == {owner.device_id, joining.device_id}, "network membership mismatch")
        print("PASS invite, independent code comparison, manager approval and join", flush=True)
        enroll_client(owner, root)
        created_bot = owner.cli("bot", *owner.client_args(), "create", "--name", "Onboarding",
                                "--call-ref", "installed-first-bot", input_text="", check=False)
        require(created_bot.returncode == 0, "installed client could not create a Bot")
        bot_id = json.loads(created_bot.stdout)["bot_id"]
        wait_for_deadline("signed history after admission", lambda: any(
            item["bot_id"] == bot_id for item in rpc(joining, "bot_list")["bots"]), timeout=50)
        print("PASS the new Node received the signed Bot profile", flush=True)
        if headless:
            def connected():
                result = joining.cli("mesh", "--data-dir", str(joining.data_dir), "status", "--json",
                                     input_text="")
                return any(r["url"].rstrip("/") == relay_url and r["connected"]
                           for r in json.loads(result.stdout)["home_relays"])

            wait_for_deadline("member admission on a private relay", connected, timeout=35)
            print("PASS headless Node connected to its private relay as a member", flush=True)
    finally:
        joining.stop()
        owner.stop()


def run(options):
    options.artifacts.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=options.artifacts.resolve(), prefix="unattended-") as temp:
        root = Path(temp)
        home = root / "profile"
        home.mkdir(mode=0o700)
        os.environ.update(HOME=str(home), TMPDIR=str(root))
        for key in list(os.environ):
            if key.startswith(("VIBEFACE_", "OPENAI_", "ANTHROPIC_", "CODEX_", "CLAUDE_", "XDG_")):
                del os.environ[key]
        entry, core, info, archive = install(root, options.binary.resolve(strict=True),
                                            options.core_binary.resolve(strict=True))
        print("PASS sealed package installation and overwrite protection", flush=True)
        for mode in ("web", "headless"):
            scenario = root / mode
            scenario.mkdir(mode=0o700)
            print(f"Checking {mode} setup through the installed CLI", flush=True)
            exercise_network(scenario, entry, core, headless=mode == "headless", loopback_only=options.loopback_only)
        if options.keep_package:
            # Only retain the two pre-install files. The fixture identities and mock metadata stay private.
            bundle = options.artifacts / "package"
            bundle.mkdir(mode=0o700)
            for path in (archive, archive.with_name(archive.name + ".sha256")):
                os.link(path, bundle / path.name)
        private_json(options.artifacts / "agent-setup.json", {
            "status": "passed", "source": info["source_commit"], "channel": info["channel"],
            "cli": stream_sha256(entry), "core": stream_sha256(core), "nodes": 4, "clients": 4,
            "modes": ["web", "headless"],
            "quic_bind": {"web": "loopback" if options.loopback_only else "default", "headless": "loopback"},
            "archive_sha256": stream_sha256(archive),
            "release_transport": "local fixture", "interactive_prompts": 0,
        })


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--core-binary", type=Path, required=True)
    parser.add_argument("--artifacts", type=Path, required=True)
    parser.add_argument("--keep-package", action="store_true", help="Keep the tested archive and its checksum")
    parser.add_argument("--loopback-only", action="store_true",
                        help="Bind both QUIC scenarios to loopback for local testing without LAN access")
    run(parser.parse_args())
