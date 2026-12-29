"""Run the cross-client copy test in a fresh quick-check checkout."""
import base64
import hashlib
import io
import os
from pathlib import Path
import re
import subprocess
import tarfile

from ci import changed_paths


def affected(base, event):
    # A main push may supersede a failed or cancelled run. Check the whole
    # snapshot there without adding a plan dependency or extra permissions.
    if event != "pull_request" or not base or base == "0" * 40:
        return True
    try:
        paths = changed_paths(base, "HEAD", event)
    except subprocess.CalledProcessError:
        return True
    return any(path.startswith(("apps/app/src/", "packages/client/src/", "apps/mobile/app/", "apps/mobile/src/"))
               or path in {".github/workflows/ci.yml", ".github/actions/setup-js/action.yml",
                           "scripts/check_copy.py", "scripts/ci.py", "packages/docs/design/web-ux.md",
                           "package.json", "apps/app/package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml"}
               for path in paths)


def typescript_pin(lock):
    # Accept only the current pnpm registry format and a single unambiguous version.
    versions = re.findall(r"^  typescript@(\d+\.\d+\.\d+):\n    resolution: \{integrity: sha512-([\w+/=]+)\}$",
                          lock, re.M)
    if len(versions) != 1:
        raise ValueError("Expected one pinned TypeScript package in pnpm-lock.yaml")
    version, digest = versions[0]
    return version, base64.b64decode(digest, validate=True)


def main():
    if not affected(os.environ["COPY_BASE"], os.environ["GITHUB_EVENT_NAME"]):
        print("No cross-client copy inputs changed.")
        return

    # The test only imports the standalone TypeScript compiler. Avoid installing
    # the monorepo or executing package scripts on the quick-check runner.
    version, expected = typescript_pin(Path("pnpm-lock.yaml").read_text())
    archive = subprocess.check_output([
        "curl", "--fail", "--silent", "--show-error", "--proto", "=https", "--retry", "2", "--max-time", "30",
        f"https://registry.npmjs.org/typescript/-/typescript-{version}.tgz",
    ])
    if hashlib.sha512(archive).digest() != expected:
        raise ValueError("TypeScript archive differs from pnpm-lock.yaml")
    target = Path("node_modules/typescript")
    target.mkdir(parents=True)
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as package:
        for name in ("package.json", "lib/typescript.js"):
            dest = target / name
            dest.parent.mkdir(exist_ok=True)
            dest.write_bytes(package.extractfile("package/" + name).read())
    subprocess.run(["node", "--experimental-strip-types", "--test", "apps/app/src/lib/copy.test.ts"], check=True)


if __name__ == "__main__":
    main()
