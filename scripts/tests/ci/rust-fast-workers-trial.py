"""Compare warm executions without changing the locked compilation, test partition or harness."""
from collections import Counter
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import subprocess
import sys

RESULT = re.compile(r"^test (.+?) \.\.\. (ok|ignored(?:, .*)?|FAILED)$", re.M)


def results(log):
    return sorted(RESULT.findall(log))


def main(first):
    assert os.environ.get("GITHUB_ACTIONS") == "true"
    assert os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
    assert first in ("default", "double")
    plan = json.loads(os.environ["CI_PLAN"])
    assert plan["full"] and len(plan["rust_packages"]) == 10 and plan["test_tiers"] == ["fast"]
    out = Path(".artifacts/rust-fast-workers")
    out.mkdir(parents=True, exist_ok=True)
    cpus = int(subprocess.check_output(["nproc"], text=True))
    assert 2 <= cpus <= 8, cpus
    profile = ["cargo", "--config", "profile.test.package.vibeface-core.opt-level=0"]
    packages = [x for package in plan["rust_packages"] for x in ("-p", package)]
    subprocess.run([*profile, "test", "--locked", "--no-run", *packages], check=True)
    summary = {"image": os.environ.get("ImageVersion"), "cpus": cpus,
               "source": plan["coverage_head"], "packages": plan["rust_packages"], "order": first, "arms": {}}
    for arm in (first, "double" if first == "default" else "default"):
        env = dict(os.environ)
        env.pop("RUST_TEST_THREADS", None)
        if arm == "double":
            env["RUST_TEST_THREADS"] = str(2 * cpus)
        time_file, log_file = out / f"{arm}-timing.json", out / f"{arm}.log"
        resources = out / f"{arm}-resources.txt"
        with log_file.open("w") as log:
            result = subprocess.run(
                ["/usr/bin/time", "-f", "%U %S %M", "-o", str(resources),
                 sys.executable, "-B", "scripts/ci.py", "test", "--tier", "fast", "--core-opt0",
                 "--plan-env", "CI_PLAN", "--timings-file", str(time_file)],
                env=env, stdout=log, stderr=subprocess.STDOUT,
            )
        body = log_file.read_text(errors="replace")
        names = results(body)
        user, system, rss = resources.read_text().splitlines()[-1].split()
        counts = Counter(status for _, status in names)
        summary["arms"][arm] = {
            "exit_code": result.returncode, "passed": counts["ok"], "counts": counts,
            "test_set_sha256": sha256(json.dumps(names).encode()).hexdigest(),
            "phases": json.loads(time_file.read_text())["phases"] if time_file.exists() else [],
            "resources": {"cpu_seconds": float(user) + float(system), "max_rss_kib": int(rss)},
            "compile_entries": len(re.findall(r"^\s+Compiling ", body, re.M)),
            "failed_names": [name for name, status in names if status == "FAILED"],
        }
        (out / "result.json").write_text(json.dumps(summary, indent=2) + "\n")
    default, double = (summary["arms"][name] for name in ("default", "double"))
    print("Rust fast workers pair: " + json.dumps(summary), flush=True)
    assert default["exit_code"] == double["exit_code"] == 0
    assert default["passed"] == double["passed"] > 1000
    assert default["test_set_sha256"] == double["test_set_sha256"]
    assert default["compile_entries"] == double["compile_entries"] == 0


if sys.argv[1] == "--self-test":
    a = "test docs/lib.rs - example (line 42) ... ok\ntest skipped ... ignored, setup\ntest failed ... FAILED\n"
    b = "\n".join(reversed(a.splitlines())) + "\n"
    assert results(a) == results(b)
    assert results(a.replace("... FAILED", "... ok")) != results(a)
    assert results(a + "test failed ... FAILED\n") != results(a)
    print("Test identity and outcome comparison PASS")
else:
    main(sys.argv[1])
