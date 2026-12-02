"""Compare the same full compiled test suite with different pagination fixtures."""
from collections import Counter
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import subprocess
import sys

RESULT = re.compile(r"^test (.+?) \.\.\. (ok|ignored|FAILED)(?:,? +[^\r\n]*)?$", re.M)
EXPECTED = "c10dde967356886bca4c189de630f67b35c9ea4ae2bf7543c9508b40ebae32ab"


def results(log):
    return sorted(RESULT.findall(re.sub(r"\x1b\[[0-9;]*[a-zA-Z]", "", log)))


def main(first):
    assert os.environ["GITHUB_ACTIONS"] == "true" and os.environ["RUNNER_ENVIRONMENT"] == "github-hosted"
    assert first in ("baseline", "candidate")
    plan = json.loads(os.environ["CI_PLAN"])
    assert plan["full"] and len(plan["rust_packages"]) == 10 and plan["test_tiers"] == ["fast"]
    out = Path(".artifacts/fast-log-fixture")
    out.mkdir(parents=True, exist_ok=True)
    packages = [x for package in plan["rust_packages"] for x in ("-p", package)]
    subprocess.run(["cargo", "--config", "profile.test.package.vibeface-core.opt-level=0",
                    "test", "--locked", "--no-run", *packages], check=True)
    summary = {"image": os.environ["ImageVersion"], "source": plan["coverage_head"], "order": first, "arms": {}}
    for arm in (first, "candidate" if first == "baseline" else "baseline"):
        env = dict(os.environ, VIBEFACE_TRIAL_PAGINATION_RECORDS="100" if arm == "baseline" else "24")
        env.pop("RUST_TEST_THREADS", None)
        timing, resources = out / f"{arm}-timing.json", out / f"{arm}-resources.txt"
        log_file = out / f"{arm}.log"
        with log_file.open("w") as log:
            status = subprocess.run(
                ["/usr/bin/time", "-f", "%U %S %M", "-o", str(resources), sys.executable, "-B",
                 "scripts/ci.py", "test", "--tier", "fast", "--core-opt0", "--plan-env", "CI_PLAN",
                 "--timings-file", str(timing)], env=env, stdout=log, stderr=subprocess.STDOUT).returncode
        body = log_file.read_text(errors="replace")
        names = results(body)
        user, system, rss = resources.read_text().splitlines()[-1].split()
        summary["arms"][arm] = {
            "exit_code": status, "counts": Counter(state for _, state in names),
            "test_set_sha256": sha256(json.dumps(names, separators=(",", ":")).encode()).hexdigest(),
            "phases": json.loads(timing.read_text())["phases"] if timing.exists() else [],
            "resources": {"cpu_seconds": float(user) + float(system), "max_rss_kib": int(rss)},
            "compile_entries": len(re.findall(r"^\s*Compiling ", re.sub(r"\x1b\[[0-9;]*[a-zA-Z]", "", body), re.M)),
            "failed_names": [name for name, state in names if state == "FAILED"],
        }
        (out / "result.json").write_text(json.dumps(summary, indent=2) + "\n")
    print("Fast log fixture pair: " + json.dumps(summary), flush=True)
    for arm in summary["arms"].values():
        assert arm["exit_code"] == 0 and arm["counts"] == {"ok": 1580, "ignored": 10}
        assert arm["test_set_sha256"] == EXPECTED and arm["compile_entries"] == 0


if __name__ == "__main__":
    if sys.argv[1] == "--self-test":
        lines = "test current ... ok\ntest other ... ignored, controlled fixture\ntest current ... ok\n"
        assert results(lines) == [("current", "ok"), ("current", "ok"), ("other", "ignored")]
        assert results(lines.replace("ignored, controlled fixture", "FAILED")) != results(lines)
    else:
        main(sys.argv[1])
