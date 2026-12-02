#!/usr/bin/env python3
"""Compare only Delivery acceptance scheduling on a fixed hosted package."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
LAB = ROOT / ".artifacts/db"
PROBE = ROOT / "tests/fixtures/delivery-probe"
SOURCE = PROBE / "src/main.rs"
TARGET = ROOT / ".artifacts/delivery-probe/target"
PROFILE = ROOT / "crates/delivery/proof/profile.json"
BASE = "57651159a94fe3f8e11b05ba9166315af866b0d1"
ARCHIVE_SHA = "b3f312bf5ab6ffb535d07a460382b41648b47ae2d3e6df78735e57b9ebed60c5"
BINARY_SHA = "834d7015133d75c35830cf3a88e486321661eab2407363235e170c921126ace5"
PROFILE_SHA = "f1034303c16be7e8577fe1f0a0ee84214f92d1c85295d4808547ea7f5f1de11b"
CASES = {
    "default-disabled-and-free-mesh", "encrypted-two-window-prepare-and-idempotent-intent",
    "free-path-has-no-financial-side-effects", "provider-prefix-crash-and-source-intent-recovery",
    "real-service-and-private-network-boundaries", "receiver-restart-original-file-and-charity-receipt",
    "unreachable-bootstrap-node-preserves-membership-and-no-finance",
}


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def verified_package():
    archive, = LAB.glob("*.tar.gz")
    if digest(archive) != ARCHIVE_SHA:
        raise ValueError("Expected the previously accepted package archive")
    subprocess.run([sys.executable, "-B", "scripts/checksum.py", str(archive) + ".sha256"], cwd=ROOT, check=True)
    unpack = LAB / "unpack"
    unpack.mkdir()
    subprocess.run(["tar", "-xzf", archive, "-C", unpack], check=True)
    package, = unpack.iterdir()
    info = json.loads((package / "BUILD-INFO.json").read_text())
    if (info["source_commit"], info["target"], digest(package / "vibeface"), digest(PROFILE)) != (
        BASE, "x86_64-unknown-linux-gnu", BINARY_SHA, PROFILE_SHA,
    ):
        raise ValueError("Unexpected immutable package source, binary or profile")
    return package, ARCHIVE_SHA


def build_probe(label):
    subprocess.run(["cargo", "build", "--manifest-path", PROBE / "Cargo.toml", "--locked"], cwd=ROOT,
        env=dict(os.environ, CARGO_TARGET_DIR=str(TARGET), VIBEFACE_PROBE_SOURCE_ROOT=str(ROOT)), check=True)
    path = LAB / label
    shutil.copy2(TARGET / "debug/vibeface-delivery-probe", path)
    return path


def run_arm(label, probe, package):
    dest = LAB / ("run-" + label)
    command = [sys.executable, "-B", "scripts/verify-node.py", "--delivery-charity",
               "--binary", package / "vibeface", "--core-binary", package / "vibeface-core",
               "--crypto-module", package / "web/vibeface_secure.js", "--artifacts", dest,
               "--delivery-probe", probe, "--delivery-source-root", ROOT, "--delivery-profile", PROFILE]
    began = time.monotonic()
    times = {}
    markers = []
    with subprocess.Popen(command, cwd=ROOT, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as run:
        for line in run.stdout:
            if match := re.fullmatch(r"PASS delivery-charity ([a-z0-9-]+)\n", line):
                label_seen = match[1]
                markers.append(label_seen)
                times[label_seen] = time.monotonic()
        status = run.wait()
    elapsed = time.monotonic() - began
    if status:
        raise ValueError(f"Delivery acceptance {label} failed, exit {status}; completed cases: {markers}")
    report_path, = dest.glob("delivery-charity-*/report.json")
    receipt = json.loads(report_path.read_text())
    if (receipt["status"] != "passed" or receipt["mode"] != "charity"
            or receipt["binary_sha256"] != BINARY_SHA or receipt["profile_sha256"] != PROFILE_SHA
            or set(receipt["passed_cases"]) != CASES or set(markers) != CASES or len(markers) != len(CASES)):
        raise ValueError("Probe arm did not prove identical coverage on the fixed package and profile")
    boundary = times["real-service-and-private-network-boundaries"] - times["provider-prefix-crash-and-source-intent-recovery"]
    print("delivery-acceptance-trial " + json.dumps({"arm": label, "seconds": round(elapsed, 3), "boundary_seconds": round(boundary, 3),
        "cases": sorted(CASES), "probe_sha256": digest(probe), "binary_sha256": BINARY_SHA,
        "profile_sha256": PROFILE_SHA}), flush=True)


def main():
    if os.environ.get("FIRST") not in ("baseline", "candidate"):
        raise ValueError("Invalid trial order")
    package, archive_hash = verified_package()
    print("delivery-acceptance-trial " + json.dumps({"archive_sha256": archive_hash, "first": os.environ["FIRST"],
                                                  "runner_image": os.environ["ImageVersion"]}), flush=True)
    original = SOURCE.read_bytes()
    candidate = build_probe("candidate")
    try:
        SOURCE.write_bytes(subprocess.check_output(["git", "show", f"{BASE}:tests/fixtures/delivery-probe/src/main.rs"], cwd=ROOT))
        baseline = build_probe("baseline")
    finally:
        SOURCE.write_bytes(original)
    if digest(candidate) == digest(baseline):
        raise ValueError("Expected two different probe binaries")
    probes = {"baseline": baseline, "candidate": candidate}
    order = ("baseline", "candidate") if os.environ["FIRST"] == "baseline" else ("candidate", "baseline")
    for label in order:
        run_arm(label, probes[label], package)


if __name__ == "__main__":
    main()
