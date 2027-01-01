#!/usr/bin/env python3
"""Run the independent source self-tests shared by CI and preflight."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from itertools import groupby
from pathlib import Path
import shlex
import subprocess
import sys


ROOT = Path(__file__).resolve().parent.parent
# These two suites create separate offline release fixtures.
PARALLEL_RELEASE_CHECKS = (
    ("scripts/tests/release/test_cli.py",),
    ("scripts/tests/release/test_publisher.py",),
)
CHECKS = (
    ("scripts/verification_harness.py", "--self-test"),
    ("scripts/ci_registry.py", "--self-test"),
    ("scripts/ci.py", "--self-test"),
    ("scripts/ci-native-cache.py", "self-test"),
    ("scripts/build-inputs.py", "self-test"),
    ("scripts/check-cli-parity.py", "--self-test"),
    ("scripts/check-delivery.py", "--self-test"),
    ("scripts/install-delivery-toolchain.py", "--self-test"),
    ("scripts/run-delivery-live.py", "--self-test"),
    ("scripts/hourly.py", "--self-test"),
    ("scripts/release.py", "self-test"),
    ("scripts/ingest-local-macos.py", "--self-test"),
    ("scripts/release-macos-local.py", "--self-test"),
    ("scripts/tests/release/test_component_identity.py",),
    *PARALLEL_RELEASE_CHECKS,
    ("scripts/tests/release/test_source.py",),
    ("scripts/release-dispatch.py", "--self-test"),
    ("scripts/check-release-workflow.py", "--self-test"),
    ("scripts/test_release_trains.py",),
    ("scripts/deploy.py", "self-test"),
    ("scripts/deploy-run.py", "self-test"),
    ("scripts/deploy-activate.py", "--self-test"),
    ("scripts/schema_additive.py", "--self-test"),
    ("deploy/runtime.py", "self-test"),
    ("deploy/static-config.py", "--self-test"),
    ("scripts/package-node-windows.py", "--self-test"),
    ("scripts/checksum.py", "--self-test"),
    ("scripts/android_signing.py", "--self-test"),
    ("scripts/ios_device.py", "--self-test"),
    ("scripts/ios_signing.py", "--self-test"),
    ("scripts/test_mobile_test.py",),
    ("scripts/offline-docs.py", "--self-test"),
    ("node", "--test", "contracts/delivery/local-evm-fixture.test.mjs"),
)


def run_check(check, *, capture=False):
    command = list(check) if check[0] == "node" else [sys.executable, "-B", *check]
    output = {"stdout": subprocess.PIPE, "stderr": subprocess.STDOUT} if capture else {}
    return subprocess.run(command, cwd=ROOT, **output)


def report(check, run):
    print(f"Source self-test: {check[0]}", flush=True)
    try:
        result = run()
    except OSError as error:
        print(f"Source self-test failed: {check[0]}: {error}", file=sys.stderr)
        return 1
    if result.stdout is not None:
        sys.stdout.buffer.write(result.stdout)
        sys.stdout.buffer.flush()
    if result.returncode:
        print(f"Source self-test failed: {check[0]} (exit {result.returncode})", file=sys.stderr)
    return result.returncode


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--list", action="store_true", help="list the checks without running them")
    if parser.parse_args().list:
        for check in CHECKS:
            print(shlex.join(check))
        return 0

    for parallel, checks in groupby(CHECKS, PARALLEL_RELEASE_CHECKS.__contains__):
        if parallel:
            with ThreadPoolExecutor(max_workers=len(PARALLEL_RELEASE_CHECKS)) as pool:
                runs = [(check, pool.submit(run_check, check, capture=True)) for check in checks]
                for check, run in runs:
                    if status := report(check, run.result):
                        return status
        else:
            for check in checks:
                if status := report(check, lambda: run_check(check)):
                    return status
    return 0


if __name__ == "__main__":
    sys.exit(main())
