#!/usr/bin/env python3
"""Optional, bounded compiler-object reuse for the Linux package producer."""
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
from contextlib import suppress
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[1]
LAB = ROOT / ".artifacts/native-compiler-cache"
PLAN = LAB / "plan.json"
OBJECTS = LAB / "objects"
BINARY = LAB / "sccache"
PREFIX = "ci-native-objects-v1-"
TARGET = "x86_64-unknown-linux-gnu"
LIMIT = 128 * 1024 * 1024
TOOL = "v0.20.1"
TOOL_SHA = "c9f6c5a3ae84d9da0956b28c357a365827bda33f3383647fc0b67484c74a5ea9"
SLOTS = (PREFIX + "slot-1", PREFIX + "slot-2")
OBJECT = re.compile(r"([0-9a-f])/([0-9a-f])/([0-9a-f]{64})$", re.ASCII)
REPO = "leaperone/vibeface"


def command(*args, env=None, timeout=15):
    return subprocess.check_output(args, cwd=ROOT, env=env, timeout=timeout,
                                   stderr=subprocess.DEVNULL).decode("utf-8").strip()


def api(path):
    return json.loads(command("gh", "api", f"repos/{REPO}/{path}"))


def full_list(path, table):
    data = api(path)
    items = data[table]
    if len(items) != data["total_count"]:
        raise ValueError("incomplete cache inventory")
    return items


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def report(phase, **values):
    print("native-compiler-cache " + json.dumps({"phase": phase, **values}), flush=True)


def environment():
    return dict(os.environ, RUSTC_WRAPPER=str(LAB / "wrapper"), CARGO_INCREMENTAL="0",
                SCCACHE_DIR=str(OBJECTS), SCCACHE_CACHE_SIZE="128M",
                SCCACHE_SERVER_UDS=str(LAB / "server.sock"), SCCACHE_CONF=str(LAB / "sccache.conf"))


def compile_tree(source):
    # These two docs are copied into the package after compile, unlike the bridge reference.
    package_guides = {"packages/docs/ci.md", "packages/docs/service-deployments.md"}
    inputs = command("git", "ls-tree", "-r", "-z", source, "--", "Cargo.lock", "Cargo.toml", ".cargo",
                     "apps/core", "apps/cli", "crates", "tests/fixtures/delivery-probe", "packages/docs",
                     "scripts/release-rustflags.py", "rust-toolchain.toml", ".github/actions/setup-rust")
    return "\0".join(row for row in inputs.split("\0") if row.partition("\t")[2] not in package_guides)


def compile_recipe(workflow):
    native = workflow.split("\n  package-native:\n", 1)[1].split("\n  package:\n", 1)[0]
    lookup, = list(re.finditer(r"(?ms)^      - name: Locate an exact native compiler cache\n.*?(?=^      - )",
                               native))
    recipe, if_count = re.subn(r"(?m)^        if: (?:>-\n(?:          [^\n]*\n)+|[^\n]+\n)", "", lookup[0])
    recipe, seed_count = re.subn(r"(?m)^          CI_NATIVE_CACHE_SEED: [^\n]*\n", "", recipe)
    if if_count != 1 or seed_count != 1:
        raise ValueError("native cache lookup no longer has the expected routing")
    return native[:lookup.start()] + recipe + native[lookup.end():]


def identity():
    source = command("git", "rev-parse", "HEAD")
    rust = command("rustc", "-vV")
    image = os.environ["ImageVersion"]
    if (source != os.environ["SOURCE_SHA"] or f"host: {TARGET}" not in rust.splitlines()
            or not re.fullmatch(r"[\d.]+", image)):
        raise ValueError("unexpected package input identity")
    git_tree = compile_tree(source)
    native = compile_recipe((ROOT/".github/workflows/ci.yml").read_text())
    key = hashlib.sha256(json.dumps((image, rust, git_tree, native, digest(Path(__file__)),
                                   os.environ.get("RUSTFLAGS"), os.environ.get("CARGO_ENCODED_RUSTFLAGS"))).encode()).hexdigest()
    return source, key


def trusted_run(run, repo_id, workflow):
    return (run["event"] == "push" and run["head_branch"] == "main" and run["workflow_id"] == workflow
            and run["repository"]["id"] == run["head_repository"]["id"] == repo_id
            and run["run_attempt"] == 1)


def same_origin(artifact, run, repo_id):
    origin = artifact.get("workflow_run") or {}
    return (origin.get("id"), origin.get("head_sha"), origin.get("head_branch"),
            origin.get("repository_id"), origin.get("head_repository_id")) == (
                run["id"], run["head_sha"], "main", repo_id, repo_id)


def seed_owner(artifact, repo_id, workflow):
    origin = artifact.get("workflow_run") or {}
    run_id = origin.get("id")
    if (artifact["expired"] or origin.get("head_branch") != "main"
            or origin.get("head_repository_id") != repo_id or origin.get("repository_id") != repo_id
            or type(run_id) is not int or run_id <= 0):
        return None
    run = api(f"actions/runs/{run_id}")
    if not trusted_run(run, repo_id, workflow) or not same_origin(artifact, run, repo_id):
        return None
    # Reserve a slot while the producer is running, but let the next writer replace a failed seed.
    if run["status"] == "completed" and run["conclusion"] != "success":
        return None
    return run


def matching_seed(artifact, run, repo_id, workflow, name):
    return (artifact["name"] == name and not artifact["expired"] and 0 < artifact["size_in_bytes"] <= LIMIT
            and type(artifact["id"]) is int and artifact["id"] > 0
            and re.fullmatch(r"sha256:[0-9a-f]{64}", artifact.get("digest") or "") is not None
            and trusted_run(run, repo_id, workflow) and run["status"] == "completed" and run["conclusion"] == "success"
            and same_origin(artifact, run, repo_id))


def available_slot(repo_id, workflow):
    for slot in SLOTS:
        items = full_list(f"actions/artifacts?name={slot}&per_page=30", "artifacts")
        if not any(seed_owner(a,repo_id,workflow) for a in items):
            return slot
    return None


def plan():
    source, key = identity()
    name = PREFIX + key
    repo_id = int(os.environ["GITHUB_REPOSITORY_ID"])
    workflow = api("actions/workflows/ci.yml")["id"]
    writer = (os.environ.get("CI_NATIVE_CACHE_SEED") == "true" and os.environ["GITHUB_EVENT_NAME"] == "push"
              and os.environ["GITHUB_REF"] == "refs/heads/main")
    current = api(f"actions/runs/{os.environ['GITHUB_RUN_ID']}") if writer else None
    writer = current is not None and trusted_run(current, repo_id, workflow) and current["head_sha"] == source and os.environ["GITHUB_RUN_ATTEMPT"] == "1"
    result = {"source": source, "key": key, "name": name, "repo_id": repo_id, "workflow": workflow, "mode": "compile"}
    candidates = full_list(f"actions/artifacts?name={name}&per_page=30", "artifacts")
    seeded = False
    for artifact in candidates:
        run = seed_owner(artifact,repo_id,workflow)
        if run is None:
            continue
        seeded = True
        if matching_seed(artifact, run, repo_id, workflow, name) and re.fullmatch(r"[0-9a-f]{40}", run["head_sha"]):
            relation = api(f"compare/{run['head_sha']}...{source}")["status"]
            if relation in ("ahead", "identical"):
                payloads = [item for item in full_list(f"actions/runs/{run['id']}/artifacts?per_page=100","artifacts")
                            if item["name"] in SLOTS and matching_seed(item,run,repo_id,workflow,item["name"])]
                if len(payloads)==1:
                    result.update(mode="restore", artifact=str(payloads[0]["id"]), donor=run["head_sha"], run_id=str(run["id"]))
                    break
    if result["mode"] == "compile" and writer and not seeded:
        if slot := available_slot(repo_id,workflow):
            result.update(mode="seed", slot=slot)
    PLAN.write_text(json.dumps(result))
    output(mode=result["mode"], artifact=result.get("artifact", ""), run_id=result.get("run_id", ""))
    report("plan", mode=result["mode"], key=key, artifact=result.get("artifact"))


def output(**values):
    with open(os.environ["GITHUB_OUTPUT"], "a") as file:
        for key, value in values.items():
            print(f"{key}={value}", file=file)


def object_name(name):
    match = OBJECT.fullmatch(name)
    return match is not None and match[1] + match[2] == match[3][:2]


def restore(archive, expected):
    if archive.stat().st_size > LIMIT or digest(archive) != expected:
        raise ValueError("cache archive bounds or digest mismatch")
    count, total = 0, 0
    with tempfile.TemporaryDirectory(dir=LAB) as directory:
        staging = Path(directory)/"objects"
        staging.mkdir()
        with tarfile.open(archive,"r:gz") as tar:
            for member in tar:
                name = PurePosixPath(member.name).as_posix()
                count += 1
                total += member.size
                if count > 4096 or total > LIMIT or member.size < 0 or member.type not in (tarfile.REGTYPE,tarfile.AREGTYPE) or not object_name(name):
                    raise ValueError("invalid cache entry")
                output_path = staging/name
                output_path.parent.mkdir(parents=True, exist_ok=True)
                with tar.extractfile(member) as data, output_path.open("xb") as file:
                    shutil.copyfileobj(data, file)
                    if file.tell()!=member.size:
                        raise ValueError("invalid cache object size")
        if not count:
            raise ValueError("empty cache")
        staging.rename(OBJECTS)


def install():
    name = f"sccache-{TOOL}-x86_64-unknown-linux-musl.tar.gz"
    archive = LAB/name
    command("curl", "--fail", "--silent", "--location", "--proto", "=https", "--proto-redir", "=https",
            "--max-time", "30", "--output", archive, f"https://github.com/mozilla/sccache/releases/download/{TOOL}/{name}", timeout=35)
    if archive.stat().st_size != 10503508 or digest(archive) != TOOL_SHA:
        raise ValueError("unexpected compiler cache tool")
    with tarfile.open(archive) as tar:
        member, = (m for m in tar if m.isfile() and PurePosixPath(m.name).name == "sccache")
        with tar.extractfile(member) as data, BINARY.open("xb") as file:
            shutil.copyfileobj(data, file)
    BINARY.chmod(0o700)


def stop(env):
    command(BINARY,"--stop-server",env=env,timeout=5)
    (LAB/"server.sock").unlink(missing_ok=True)


def prepare():
    state = json.loads(PLAN.read_text())
    if state["mode"] == "restore":
        receipt = json.loads((LAB/"download/receipt.json").read_text())
        if (receipt["source"],receipt["key"]) != (state["donor"],state["key"]):
            raise ValueError("cache receipt differs from admitted source")
        restore(LAB/"download/objects.tar.gz", receipt["sha256"])
    elif state["mode"] != "seed":
        return
    install()
    wrapper = LAB/"wrapper"
    wrapper.write_text(f'#!/usr/bin/env bash\nexec python3 -B {shlex.quote(str(Path(__file__).resolve()))} rustc "$@"\n')
    wrapper.chmod(0o700)
    (LAB/"sccache.conf").touch()
    env = environment()
    try:
        command(BINARY,"--start-server",env=env)
        with (LAB/"build-env").open("w") as file:
            for name in ("RUSTC_WRAPPER","CARGO_INCREMENTAL","SCCACHE_DIR","SCCACHE_CACHE_SIZE","SCCACHE_SERVER_UDS","SCCACHE_CONF"):
                print(f"export {name}={shlex.quote(env[name])}",file=file)
        output(ready="true")
    except (OSError,subprocess.SubprocessError):
        with suppress(OSError,subprocess.SubprocessError):
            stop(env)
        raise
    report("prepare",mode=state["mode"])


def finish():
    state = json.loads(PLAN.read_text())
    env = environment()
    if (LAB/"disabled").exists():
        with suppress(OSError,subprocess.SubprocessError):
            stop(env)
        report("fallback", operation="compile", reason="cache client")
        return
    try:
        stats = json.loads(command(BINARY,"--show-stats","--stats-format=json",env=env))["stats"]
        report("stats", mode=state["mode"], rust_hits=stats["cache_hits"]["counts"].get("Rust",0),
               rust_misses=stats["cache_misses"]["counts"].get("Rust",0))
    finally:
        stop(env)
    if state["mode"] != "seed" or os.environ["NATIVE_BUILD_SUCCESS"] != "true" or available_slot(state["repo_id"],state["workflow"]) != state["slot"]:
        return
    files = [f for f in OBJECTS.rglob("*") if f.is_file() and object_name(f.relative_to(OBJECTS).as_posix())]
    if not files or sum(f.stat().st_size for f in files)>LIMIT:
        return
    archive = LAB/"objects.tar.gz"
    with tarfile.open(archive,"w:gz",compresslevel=1) as tar:
        for f in sorted(files):
            tar.add(f,arcname=f.relative_to(OBJECTS).as_posix())
    if archive.stat().st_size > LIMIT:
        return
    (LAB/"receipt.json").write_text(json.dumps({"source":state["source"],"key":state["key"],"sha256":digest(archive)}))
    output(name=state["name"], slot=state["slot"])
    report("seed", bytes=archive.stat().st_size)


def rustc(args):
    names = [args[i+1] for i,arg in enumerate(args[:-1]) if arg=="--crate-name"]
    disabled = LAB/"disabled"
    if not names or not names[0].startswith("vibeface") or disabled.exists():
        os.execvp(args[0],args)
    result = subprocess.run([BINARY,*args],stderr=subprocess.PIPE)
    if result.returncode == 2 and result.stderr.startswith(b"sccache: error:"):
        # The pinned client can fail while contacting its server without invoking rustc.
        with suppress(OSError):
            disabled.touch()
        print("native-compiler-cache: client error, using the original compiler",file=sys.stderr,flush=True)
        os.execvp(args[0],args)
    sys.stderr.buffer.write(result.stderr)
    raise SystemExit(result.returncode if result.returncode >= 0 else 128-result.returncode)


def self_test():
    from unittest.mock import patch

    run = dict(id=7, head_sha="a"*40, head_branch="main", event="push", workflow_id=2, run_attempt=1,
               head_repository={"id": 1}, repository={"id": 1}, status="completed", conclusion="failure")
    artifact = dict(name=SLOTS[0], id=11, size_in_bytes=8, digest="sha256:"+"0"*64, expired=False,
                    workflow_run=dict(id=7, head_sha=run["head_sha"], head_branch="main",
                                      repository_id=1, head_repository_id=1))
    with patch(__name__+".api", return_value=run), patch(__name__+".full_list", return_value=[artifact]):
        for conclusion in ("failure", "cancelled", "timed_out"):
            run["conclusion"] = conclusion
            assert seed_owner(artifact, 1, 2) is None
            assert available_slot(1, 2) == SLOTS[0]
        run.update(status="in_progress", conclusion=None)
        assert seed_owner(artifact, 1, 2) and available_slot(1, 2) is None
        assert not matching_seed(artifact, run, 1, 2, SLOTS[0])
        run.update(status="completed", conclusion="success")
        assert seed_owner(artifact, 1, 2) and matching_seed(artifact, run, 1, 2, SLOTS[0])
        run["head_repository"] = {"id": 3}
        assert seed_owner(artifact, 1, 2) is None

    workflow = (ROOT/".github/workflows/ci.yml").read_text()
    recipe = compile_recipe(workflow)
    first = workflow.index("      - name: Locate an exact native compiler cache")
    prefix, lookup = workflow[:first], workflow[first:]
    condition = "github.repository == 'leaperone/vibeface'"
    seed = "CI_NATIVE_CACHE_SEED: ${{ needs.plan.outputs.delivery }}"
    assert condition in lookup and seed in lookup
    assert compile_recipe(prefix+lookup.replace(condition, "false", 1).replace(seed, "CI_NATIVE_CACHE_SEED: false", 1)) == recipe
    for old, new in (
        ("SOURCE_SHA: ${{ needs.plan.outputs.source_sha }}", "SOURCE_SHA: unknown"),
        ("cargo build --release -p vibeface", "cargo build --debug -p vibeface"),
    ):
        assert old in lookup
        assert compile_recipe(prefix+lookup.replace(old, new, 1)) != recipe

    LAB.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=LAB.parent) as folder, patch(__name__ + ".ROOT", Path(folder)):
        command("git", "init", "-q")
        docs = ROOT/"packages/docs"
        docs.mkdir(parents=True)
        for name in ("ci.md", "service-deployments.md", "codex-app-server.md"):
            (docs/name).write_text("original")
        def save():
            command("git", "add", "packages/docs")
            return compile_tree(command("git", "write-tree"))
        baseline = save()
        for name in ("ci.md", "service-deployments.md"):
            (docs/name).write_text("packaging guide edit")
            assert save() == baseline
        (docs/"codex-app-server.md").write_text("embedded reference edit")
        assert save() != baseline
    print("Linux compiler cache inputs and lookup routing self-test passed")


if __name__=="__main__":
    if sys.argv[1]=="self-test":
        self_test()
        sys.exit(0)
    if sys.argv[1]=="rustc":
        rustc(sys.argv[2:])
    try:
        if os.environ.get("GITHUB_REPOSITORY") != REPO:
            raise ValueError("cache scope")
        LAB.mkdir(parents=True,exist_ok=True)
        {"plan":plan,"prepare":prepare,"finish":finish}[sys.argv[1]]()
    except (OSError,ValueError,KeyError,TypeError,IndexError,subprocess.SubprocessError,tarfile.TarError) as error:
        report("fallback", operation=sys.argv[1], reason=type(error).__name__)
