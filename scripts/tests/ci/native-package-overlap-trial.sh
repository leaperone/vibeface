#!/usr/bin/env bash
set -euo pipefail
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted ]]
[[ "$PWD" == "$GITHUB_WORKSPACE" && "$(git rev-parse HEAD)" == "$GITHUB_SHA" ]]
target=x86_64-unknown-linux-gnu
work="$PWD/.artifacts/native-package-overlap"
mkdir -p "$work/proof"
case "$1" in
  native)
    [[ "${EXACT_CACHE_HIT:-}" == true && "$(rustc -vV | sed -n 's/^host: //p')" == "$target" ]]
    CARGO_ENCODED_RUSTFLAGS="$(python3 -B scripts/release-rustflags.py)"
    export CARGO_ENCODED_RUSTFLAGS
    cargo build --release -p vibeface -p vibeface-core --locked --target "$target"
    mkdir "$work/native"
    cp "target/$target/release/vibeface" "target/$target/release/vibeface-core" "$work/native"
    (cd "$work/native"; sha256sum vibeface vibeface-core > SHA256SUMS)
    printf '%s\n%s\n' "$GITHUB_SHA" "$target" > "$work/native/SOURCE"
    exit 0
    ;;
  serial)
    [[ "${EXACT_CACHE_HIT:-}" == true && "$(rustc -vV | sed -n 's/^host: //p')" == "$target" ]]
    bash scripts/package-node.sh --target "$target" --output "$work/package"
    ;;
  split)
    native="$work/native"
    for part in SOURCE SHA256SUMS vibeface vibeface-core; do
      [[ -f "$native/$part" && ! -L "$native/$part" ]]
    done
    [[ "$(cat "$native/SOURCE")" == "$(printf '%s\n%s' "$GITHUB_SHA" "$target")" ]]
    [[ "$(cd "$native"; sha256sum vibeface vibeface-core)" == "$(cat "$native/SHA256SUMS")" ]]
    chmod +x "$native/vibeface" "$native/vibeface-core"
    PYTHONPATH=scripts python3 -B - "$work" "$target" <<'PY'
from pathlib import Path
import sys
import release_assembly as assembly
import release_context

work, target = Path(sys.argv[1]), sys.argv[2]
name = f"vibeface-{release_context.read_version('cli')}-{target}"
staging = work / "staging" / name
assembly.stage_node_binaries(staging, target, work/"native/vibeface", work/"native/vibeface-core")
assembly.archive_local_node(staging, target, assembly.prepare_node_web(), work/"package"/(name + ".tar.gz"))
PY
    ;;
  *) exit 2 ;;
esac

shopt -s nullglob
archives=("$work/package"/*.tar.gz)
[[ "${#archives[@]}" == 1 ]]
archive="${archives[0]}"
python3 -B scripts/checksum.py "$archive.sha256"
mkdir "$work/unpacked"
tar -xzf "$archive" -C "$work/unpacked"
package="$work/unpacked/$(basename "$archive" .tar.gz)"
PYTHONPATH=scripts python3 -B - "$package" "$archive" "$target" "$work/proof/receipt.json" <<'PY'
import json
import os
import subprocess
import sys
from pathlib import Path
import release_archive
import release_context
import release_format

package, archive, target, output = map(Path, sys.argv[1:])
build = release_format.verify_build_info(json.loads((package/"BUILD-INFO.json").read_text()),
                                       release_context.contracts(), release_context.runtime_definitions())
assert build["source_commit"] == os.environ["GITHUB_SHA"] and build["target"] == str(target)
for program, version in (("vibeface", build["version"]), ("vibeface-core", build["core_version"])):
    exe = str(package/program)
    assert subprocess.check_output([exe,"--version"], text=True).strip() == f"{program} {version}"
    subprocess.run([exe,"--help"],stdout=subprocess.DEVNULL,check=True)
output.write_text(json.dumps({"build":build,"archive_sha256":release_archive.digest(archive),
                              "files":release_archive.files(package)},sort_keys=True) + "\n")
PY
python3 -B scripts/verify-node.py --binary "$package/vibeface" --core-binary "$package/vibeface-core" \
  --crypto-module "$package/web/vibeface_secure.js" --artifacts "$work/proof" --web-only
