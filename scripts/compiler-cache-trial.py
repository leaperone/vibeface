#!/usr/bin/env python3
"""Measure a branch-scoped workspace compiler cache without changing normal CI outputs."""
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import time

ROOT = Path(__file__).resolve().parents[1]
TRIAL = ROOT / ".artifacts/compiler-cache-trial"
BINARY = TRIAL / "sccache"
SEED = TRIAL / "seed"
ARCHIVE = TRIAL / "compiler-cache.tar.gz"
DOWNLOAD = TRIAL / "restored-download/compiler-cache.tar.gz"
RELEASE = "v0.20.1"
TARBALL = f"sccache-{RELEASE}-x86_64-unknown-linux-musl.tar.gz"
SHA = "c9f6c5a3ae84d9da0956b28c357a365827bda33f3383647fc0b67484c74a5ea9"
TARGET = "x86_64-unknown-linux-gnu"
TOOLS = ("vibeface", "vibeface-core", "vibeface-delivery-probe")


def digest(path):
    checksum = hashlib.sha256()
    with path.open("rb") as file:
        for block in iter(lambda: file.read(1024 * 1024), b""):
            checksum.update(block)
    return checksum.hexdigest()


def run(*argv, env=None, capture=False):
    result = subprocess.run(argv, cwd=ROOT, env=env, check=True, text=True,
                            stdout=subprocess.PIPE if capture else None, timeout=120)
    return result.stdout.strip() if capture else None


def install():
    start = time.monotonic()
    archive = TRIAL / TARBALL
    url = f"https://github.com/mozilla/sccache/releases/download/{RELEASE}/{TARBALL}"
    run("curl", "--fail", "--silent", "--show-error", "--location", "--proto", "=https",
        "--max-time", "90", "--output", archive, url)
    if archive.stat().st_size != 10503508 or digest(archive) != SHA:
        raise SystemExit("Unexpected compiler cache tool digest")
    with tarfile.open(archive) as tar:
        members = [m for m in tar if Path(m.name).name == "sccache" and m.isfile()]
        if len(members) != 1:
            raise SystemExit("Unexpected compiler cache release layout")
        with tar.extractfile(members[0]) as reader, BINARY.open("wb") as writer:
            shutil.copyfileobj(reader, writer)
    BINARY.chmod(0o700)
    return round(time.monotonic() - start, 4)


def wrapper(args):
    names = [args[i + 1] for i, token in enumerate(args[:-1]) if token == "--crate-name"]
    if not names or not names[0].startswith("vibeface"):
        os.execvp(args[0], args)
    outputs = [args[i + 1] for i, token in enumerate(args[:-1]) if token == "--crate-type"]
    executable = "--test" in args or any(x in ("bin", "cdylib", "dylib", "staticlib") for x in outputs)
    if os.environ["TRIAL_ENGINE"] == "cache":
        args = [str(BINARY), *args]
    start = time.monotonic()
    result = subprocess.run(args)
    record = json.dumps({"with_link_output": executable, "seconds": round(time.monotonic() - start, 4)})
    fd = os.open(os.environ["TRIAL_RUSTC_TRACE"], os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
    try:
        os.write(fd, (record + "\n").encode())
    finally:
        os.close(fd)
    raise SystemExit(result.returncode)


def workspace_sources():
    tracked = subprocess.check_output(["git", "ls-files", "-z", "--", "apps", "crates", "tests/fixtures/delivery-probe"], cwd=ROOT)
    paths = [ROOT / os.fsdecode(path) for path in tracked.split(b"\0") if path.endswith(b".rs")]
    if len(paths) < 20 or any("trash" in str(path).lower() or path.is_symlink() or not path.is_file() for path in paths):
        raise SystemExit("Unexpected trial source set")
    return paths


def native_outputs():
    producer = ROOT / "target" / TARGET / "release"
    names = {name: digest(producer / name) for name in TOOLS[:2]}
    probe = TRIAL.parent / "delivery-probe/target/debug"
    names[TOOLS[2]] = digest(probe / TOOLS[2])
    return names


def compile_commands(env):
    flags = run("python3", "-B", "scripts/release-rustflags.py", capture=True, env=env)
    probe = str(TRIAL.parent / "delivery-probe/target")
    return [
        (["cargo", "build", "--release", "-p", "vibeface", "-p", "vibeface-core", "--locked", "--target", TARGET],
         {**env, "CARGO_ENCODED_RUSTFLAGS": flags}),
        (["cargo", "build", "--manifest-path", "tests/fixtures/delivery-probe/Cargo.toml", "--locked"],
         {**env, "CARGO_TARGET_DIR": probe, "VIBEFACE_PROBE_SOURCE_ROOT": str(ROOT)}),
    ]


def perform(label, paths, cache_dir=None):
    trace = TRIAL / f"{label}-rustc.jsonl"
    trace.write_text("")
    env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_INCREMENTAL="0",
               RUSTC_WRAPPER=str(TRIAL / "rustc-wrapper"), TRIAL_ENGINE="cache" if cache_dir else "baseline",
               TRIAL_RUSTC_TRACE=str(trace))
    setup = 0.0
    if cache_dir:
        env.update(SCCACHE_DIR=str(cache_dir), SCCACHE_CACHE_SIZE="512M",
                   SCCACHE_SERVER_UDS=str(TRIAL / f"{label}.sock"),
                   SCCACHE_CONF=str(TRIAL / "sccache.conf"))
        began = time.monotonic()
        run(BINARY, "--start-server", env={**env, "TMPDIR": str(TRIAL / "tmp")}, capture=True)
        setup = time.monotonic() - began
    try:
        for path in paths:
            os.utime(path, None)
        command_times = []
        logs = []
        for i, (command, command_env) in enumerate(compile_commands(env)):
            log = TRIAL / f"{label}-{i}.log"
            with log.open("w") as out:
                start = time.monotonic()
                ret = subprocess.run(command, env=command_env, cwd=ROOT, text=True,
                                     stdout=out, stderr=subprocess.STDOUT, timeout=1200)
                command_times.append(round(time.monotonic() - start, 4))
            text = log.read_text(encoding="utf-8", errors="replace")
            text = re.sub(r"\x1b\[[0-9;]*[a-zA-Z]", "", text)
            if ret.returncode:
                print(f"Trial arm {label}, command {i}, exit {ret.returncode}", flush=True)
                print("\n".join(line for line in text.splitlines()
                                if line.startswith(("error:", "error[", "test result: FAILED"))
                                or re.match(r"^test [A-Za-z0-9_:]+ \.\.\. FAILED", line))[-3000:], flush=True)
                raise SystemExit(ret.returncode)
            logs.append(text)
        cargo_entries = re.findall(r"^\s*Compiling (\S+)", "\n".join(logs), re.M)
        result = dict(arm=label, seconds=command_times, startup_s=round(setup, 4),
                      workspace_compile_entries=sum(n.startswith("vibeface") for n in cargo_entries),
                      other_compile_entries=sum(not n.startswith("vibeface") for n in cargo_entries))
        records = [json.loads(line) for line in trace.read_text().splitlines()]
        result["rustc_cumulative_seconds"] = {
            "with_link_output": round(sum(x["seconds"] for x in records if x["with_link_output"]), 4),
            "other": round(sum(x["seconds"] for x in records if not x["with_link_output"]), 4),
        }
        result["native_sha256"] = native_outputs()
        if cache_dir:
            stats = json.loads(run(BINARY, "--show-stats", "--stats-format=json", env=env, capture=True))["stats"]
            result["rust_hits"] = stats["cache_hits"]["counts"].get("Rust", 0)
            result["rust_misses"] = stats["cache_misses"]["counts"].get("Rust", 0)
            result["not_cacheable"] = stats["not_cached"]
        print("compiler-cache-trial " + json.dumps(result), flush=True)
        return result
    finally:
        if cache_dir:
            run(BINARY, "--stop-server", env=env, capture=True)


def restore(label, expected_sha256):
    destination = TRIAL / label
    start = time.monotonic()
    if digest(DOWNLOAD) != expected_sha256:
        raise SystemExit("Transferred compiler cache archive differs")
    with tarfile.open(DOWNLOAD) as archive:
        for member in archive:
            path = (destination / member.name).resolve()
            if not path.is_relative_to(destination) or not (member.isdir() or member.isfile()):
                raise SystemExit("Unexpected compiler cache archive member")
            if member.isdir():
                path.mkdir(parents=True, exist_ok=True)
            else:
                path.parent.mkdir(parents=True, exist_ok=True)
                with archive.extractfile(member) as reader, path.open("xb") as writer:
                    shutil.copyfileobj(reader, writer)
    return destination, round(time.monotonic() - start, 4)


def emit(**values):
    print("compiler-cache-trial " + json.dumps(values), flush=True)


def choose_seed(pages, attempt, image):
    prefix = f"compiler-cache-seed-{attempt}-{image}-"
    names = {prefix + slot for slot in ("a", "b", "c")}
    matching = [item["id"] for page in pages for item in page["artifacts"]
                if item["name"] in names
                and not item["expired"] and type(item["id"]) is int and item["id"] > 0]
    return min(matching, default=None)


def select_seed():
    attempt = os.environ["GITHUB_RUN_ATTEMPT"]
    image = os.environ["ImageVersion"]
    route = f"repos/{os.environ['GITHUB_REPOSITORY']}/actions/runs/{os.environ['GITHUB_RUN_ID']}/artifacts?per_page=30"
    seed_id = None
    for retry in range(3):
        pages = json.loads(run("gh", "api", "--paginate", "--slurp", route, capture=True))
        seed_id = choose_seed(pages, attempt, image)
        if seed_id is not None:
            break
        if retry < 2:
            time.sleep(2)
    emit(phase="select-seed", runner_image=image, artifact_id=seed_id)
    if seed_id is None:
        raise SystemExit("No seed from this workflow attempt matches the runner image")
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        output.write(f"artifact_id={seed_id}\n")


def main():
    mode, = sys.argv[1:]
    if mode == "select":
        select_seed()
        return
    if mode not in ("seed", "pair"):
        raise SystemExit("Expected seed or pair")
    head = run("git", "rev-parse", "HEAD", capture=True)
    rust = run("rustc", "-vV", capture=True)
    if head != os.environ["GITHUB_SHA"] or rust.split("host: ")[-1].splitlines()[0] != TARGET:
        raise SystemExit("Unexpected trial source or native hosted target")
    identity = {"head": head, "rustc": rust, "runner_image": os.environ["ImageVersion"]}
    paths = workspace_sources()
    (TRIAL / "tmp").mkdir(parents=True, exist_ok=True)
    wrapper_path = TRIAL / "rustc-wrapper"
    wrapper_path.write_text(f"#!/usr/bin/env bash\nexec python3 -B {shlex.quote(str(Path(__file__).resolve()))} rustc \"$@\"\n")
    wrapper_path.chmod(0o700)
    (TRIAL / "sccache.conf").write_text("\n")
    setup = install()
    if mode == "seed":
        for command, env in compile_commands(dict(os.environ)):
            subprocess.run(command, cwd=ROOT, env=env, check=True, timeout=1200)
        expected = native_outputs()
        seeded = perform("seed", paths, SEED)
        if seeded["native_sha256"] != expected:
            raise SystemExit("Seed changed the stock binaries")
        began = time.monotonic()
        with tarfile.open(ARCHIVE, "w:gz", compresslevel=1) as archive:
            archive.add(SEED, arcname=".")
        sha256 = digest(ARCHIVE)
        (TRIAL / "seed-receipt.json").write_text(json.dumps({"identity": identity, "native_sha256": expected,
                                                            "cache_sha256": sha256}) + "\n")
        emit(phase="seed-cost", identity=identity, tool_setup_s=setup, archive_bytes=ARCHIVE.stat().st_size,
             archive_pack_and_hash_s=round(time.monotonic() - began, 4))
        return

    receipt = json.loads((DOWNLOAD.parent / "seed-receipt.json").read_text())
    if receipt["identity"] != identity:
        raise SystemExit("Seed source, toolchain or runner image differs")
    cache, restore_s = restore("restore", receipt["cache_sha256"])
    order = os.environ["PILOT_ORDER"]
    if order not in ("baseline", "candidate"):
        raise SystemExit("Invalid pair order")
    second = "baseline" if order == "candidate" else "candidate"
    arms = {label: perform(label, paths, cache if label == "candidate" else None) for label in (order, second)}
    before, after = arms["baseline"], arms["candidate"]
    equal = after["native_sha256"] == before["native_sha256"] == receipt["native_sha256"]
    warm = not (before["other_compile_entries"] or after["other_compile_entries"])
    rebuild = min(before["workspace_compile_entries"], after["workspace_compile_entries"]) >= 8
    emit(phase="pair", identity=identity, first=order, tool_setup_s=setup, restore_validate_extract_s=restore_s,
         equal_results=equal, warm_dependencies=warm, rebuild=rebuild, rust_hits=after["rust_hits"])
    if not (equal and warm and rebuild and after["rust_hits"] > 0):
        raise SystemExit("Pair did not verify equivalent workspace builds with a real cache hit")

    if os.environ["PILOT_COLD"] == "true":
        protocol = ROOT / "crates/protocol/src/lib.rs"
        original = protocol.read_bytes()
        try:
            protocol.write_bytes(original + b"\n#[doc(hidden)]\npub const CI_CACHE_TRIAL_MARKER: u64 = 481;\n")
            cold_cache, cold_restore_s = restore("cold-restore", receipt["cache_sha256"])
            cold = perform("cold-candidate", paths, cold_cache)
            default = perform("cold-baseline", paths)
            cold_equal = cold["native_sha256"] == default["native_sha256"]
            changed = cold["native_sha256"]["vibeface-delivery-probe"] != receipt["native_sha256"]["vibeface-delivery-probe"]
            emit(phase="changed-dependency", restore_validate_extract_s=cold_restore_s, equal_results=cold_equal,
                 probe_changed=changed, rust_misses=cold["rust_misses"])
            if not (cold_equal and changed and cold["rust_misses"] > 0):
                raise SystemExit("Changed dependency did not produce a verified compiler cache miss")
        finally:
            protocol.write_bytes(original)


if __name__ == "__main__":
    if sys.argv[1:2] == ["rustc"]:
        wrapper(sys.argv[2:])
    else:
        main()
