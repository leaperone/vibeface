"""Select the local client checks. Release workflows always build the complete Web app."""
import os
import re
import subprocess

from ci import changed_paths, git


def mobile_only(base):
    try:
        paths = changed_paths(base, "HEAD", "pull_request")
        return (bool(paths) and all(p.startswith(("apps/mobile/app/", "apps/mobile/src/")) for p in paths)
                and not git("status", "--porcelain"))
    except subprocess.CalledProcessError:
        return False


def main():
    if mobile_only(os.environ.get("BASE_SHA") or "origin/main"):
        subprocess.run(["pnpm", "check:ui"], check=True)
        tests = ["node", "--experimental-strip-types", "--test"]
        subprocess.run([*tests, "apps/app/src/lib/copy.test.ts", "apps/app/src/lib/delivery-reservations.test.ts"], check=True)
        # Node exits successfully even when the name filter no longer matches a test.
        recovery = subprocess.run([*tests, "--test-reporter=tap", "--test-name-pattern=^the Mobile recovery panel",
                                   "apps/app/src/features/identity/connection-lane.test.ts"],
                                  text=True, stdout=subprocess.PIPE, check=False)
        print(recovery.stdout, end="")
        recovery.check_returncode()
        if not re.search(r"^ok [0-9]+ - the Mobile recovery panel .*", recovery.stdout, re.M) or not re.search(
                r"^# pass [1-9]", recovery.stdout, re.M):
            raise RuntimeError("The Mobile recovery test did not run")
        # The full path runs this check via check-web.sh.
        subprocess.run(["pnpm", "--filter", "@vibeface/client", "run", "typecheck"], check=True)
        return
    subprocess.run(["bash", "scripts/build-web-crypto.sh"], check=True)
    subprocess.run(["bash", "scripts/build-web.sh"], check=True)
    subprocess.run(["cargo", "build", "-p", "vibeface", "-p", "vibeface-core", "--locked"], check=True)
    subprocess.run(["python3", "scripts/verify-node.py", "--binary", "target/debug/vibeface",
                    "--core-binary", "target/debug/vibeface-core", "--app-dir", "apps/app/dist/client",
                    "--crypto-module", "apps/app/dist/client/vibeface_secure.js",
                    "--artifacts", ".artifacts/preflight-web", "--web-only"], check=True)


if __name__ == "__main__":
    main()
