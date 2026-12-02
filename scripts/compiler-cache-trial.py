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


def native_outputs(official=False):
    producer = TRIAL.parent / "ci-native" if official else ROOT / "target" / TARGET / "release"
    names = {name: digest(producer / name) for name in TOOLS[:2]}
    probe = producer if official else TRIAL.parent / "delivery-probe/target/debug"
    names[TOOLS[2]] = digest(probe / TOOLS[2])
    return names


def compile_commands(lane, env, seed):
    if lane == "fast":
        packages = json.loads(os.environ["CI_PLAN"])["rust_packages"]
        if "vibeface-core" not in packages or len(packages) < 8:
            raise SystemExit("Expected full fast test selection")
        args = [part for p in packages for part in ("-p", p)]
        if seed:
            return [(["cargo", "--config", "profile.test.package.vibeface-core.opt-level=0",
                       "test", "--locked", "--no-run", *args], env)]
        return [(["python3", "-B", "scripts/ci.py", "test", "--tier", "fast", "--core-opt0",
                  "--packages", *packages], env)]
    flags = run("python3", "-B", "scripts/release-rustflags.py", capture=True, env=env)
    probe = str(TRIAL.parent / "delivery-probe/target")
    return [
        (["cargo", "build", "--release", "-p", "vibeface", "-p", "vibeface-core", "--locked", "--target", TARGET],
         {**env, "CARGO_ENCODED_RUSTFLAGS": flags}),
        (["cargo", "build", "--manifest-path", "tests/fixtures/delivery-probe/Cargo.toml", "--locked"],
         {**env, "CARGO_TARGET_DIR": probe, "VIBEFACE_PROBE_SOURCE_ROOT": str(ROOT)}),
    ]


def perform(lane, label, paths, cache_dir=None, seed=False):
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
        for i, (command, command_env) in enumerate(compile_commands(lane, env, seed)):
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
        if lane == "fast" and not seed:
            marker = re.search(r"^Rust test timing: (.*)$", logs[0], re.M)
            matches = sorted(re.findall(r"^test (\S+) \.\.\. (ok|ignored.*|FAILED)\s*$", logs[0], re.M))
            if not marker or len(matches) < 1000:
                raise SystemExit("Incomplete fast test timing or outcome list")
            result["test_phases"] = json.loads(marker[1])["phases"]
            result["test_names_results_sha256"] = hashlib.sha256(json.dumps(matches).encode()).hexdigest()
            result["test_count"] = len(matches)
        elif lane == "native":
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


def restore(label, incoming=DOWNLOAD):
    destination = TRIAL / label
    start = time.monotonic()
    if digest(incoming) != (TRIAL / "seed.sha256").read_text().strip():
        raise SystemExit("Transferred compiler cache archive differs")
    with tarfile.open(incoming) as archive:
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


def main():
    mode, lane = sys.argv[1:]
    if mode not in ("seed", "pair") or lane not in ("fast", "native"):
        raise SystemExit("Expected seed/pair and fast/native")
    if run("git", "rev-parse", "HEAD", capture=True) != os.environ["GITHUB_SHA"]:
        raise SystemExit("Trial checkout differs from the CI source")
    if run("rustc", "-vV", capture=True).split("host: ")[-1].splitlines()[0] != TARGET:
        raise SystemExit("Expected the native hosted Linux target")
    TRIAL.mkdir(parents=True, exist_ok=True)
    (TRIAL / "tmp").mkdir(exist_ok=True)
    paths = workspace_sources()
    if mode == "seed":
        wrapper_path = TRIAL / "rustc-wrapper"
        wrapper_path.write_text(f"#!/usr/bin/env bash\nexec python3 -B {shlex.quote(str(Path(__file__).resolve()))} rustc \"$@\"\n")
        wrapper_path.chmod(0o700)
        (TRIAL / "sccache.conf").write_text("\n")
        setup = install()
        perform(lane, "seed", paths, SEED, seed=True)
        start = time.monotonic()
        with tarfile.open(ARCHIVE, "w:gz", compresslevel=1) as archive:
            archive.add(SEED, arcname=".")
        (TRIAL / "seed.sha256").write_text(digest(ARCHIVE) + "\n")
        print("compiler-cache-trial " + json.dumps({"tool_setup_s": setup, "archive_bytes": ARCHIVE.stat().st_size,
              "archive_pack_and_hash_s": round(time.monotonic() - start, 4), "lane": lane}), flush=True)
        return
    transport_ok = lane == "native" and os.environ.get("PILOT_TRANSFER_OUTCOME") == "success"
    incoming = DOWNLOAD if transport_ok else ARCHIVE
    cache, restore_s = restore("restore", incoming)
    # Alternate order across the two lanes in this pilot; repeated lane-specific pairs follow.
    if lane == "fast":
        before = perform(lane, "baseline", paths)
        after = perform(lane, "candidate", paths, cache)
        equal = before["test_names_results_sha256"] == after["test_names_results_sha256"]
    else:
        after = perform(lane, "candidate", paths, cache)
        before = perform(lane, "baseline", paths)
        equal = after["native_sha256"] == before["native_sha256"] == native_outputs(official=True)
    print("compiler-cache-trial " + json.dumps({"phase": "pair", "lane": lane, "restore_validate_extract_s": restore_s,
          "remote_transfer": transport_ok, "equal_results": equal, "warm_dependencies": not (before["other_compile_entries"] or after["other_compile_entries"])}),
          flush=True)
    if not equal:
        raise SystemExit("Compiler cache pilot changed the verified output")
    if lane == "native":
        # Check an inherited cache with a changed dependency after uploading the
        # genuine acceptance input. All edits are confined to this runner.
        protocol = ROOT / "crates/protocol/src/lib.rs"
        original = protocol.read_bytes()
        try:
            protocol.write_bytes(original + b"\n#[doc(hidden)]\npub const CI_CACHE_TRIAL_MARKER: u64 = 481;\n")
            cold_cache, cold_restore_s = restore("cold-restore", incoming)
            cold = perform(lane, "cold-candidate", paths, cold_cache)
            default = perform(lane, "cold-baseline", paths)
            cold_equal = cold["native_sha256"] == default["native_sha256"]
            print("compiler-cache-trial " + json.dumps({"phase": "changed-dependency", "lane": lane,
                  "restore_validate_extract_s": cold_restore_s, "equal_results": cold_equal}), flush=True)
            if not cold_equal or not cold["rust_misses"]:
                raise SystemExit("Changed dependency did not produce a verified compiler cache miss")
        finally:
            protocol.write_bytes(original)
        if not transport_ok:
            raise SystemExit("Native pilot measured a local fallback but its Actions download failed")


if __name__ == "__main__":
    if sys.argv[1:2] == ["rustc"]:
        wrapper(sys.argv[2:])
    else:
        main()
