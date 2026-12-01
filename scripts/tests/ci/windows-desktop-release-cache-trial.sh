#!/usr/bin/env bash
set -euo pipefail

[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted && "${RUNNER_OS:-}" == Windows ]]
[[ "$PWD" == "$(cd -- "$GITHUB_WORKSPACE" && pwd -P)" && ! -L target ]]
app=vibeface-desktop
target=x86_64-pc-windows-msvc
[[ "$(git rev-parse HEAD)" == "$GITHUB_SHA" && "$(rustc -vV | sed -n 's/^host: //p')" == "$target" ]]

arm=$1
case "$arm" in
  seed) ;;
  cold) [[ ! -e target ]] ;;
  warm) [[ "${EXACT_CACHE_HIT:-}" == true && -d target ]] ;;
  *) exit 2 ;;
esac
# The pair must start each arm from a different fresh target directory state
# at the same path. Only the trial's disposable Windows runner is cleaned.
if [[ "$arm" != seed ]]; then
  trap 'rm -rf -- "$PWD/target"' EXIT
fi

out="$PWD/.artifacts/windows-desktop-release-cache-trial"
mkdir -p "$out"
export CARGO_INCREMENTAL=0 CARGO_TERM_COLOR=never
CARGO_ENCODED_RUSTFLAGS="$("$PY" -B scripts/release-rustflags.py)"
CARGO_ENCODED_RUSTFLAGS+=$'\x1f-C\x1ftarget-feature=+crt-static'
export CARGO_ENCODED_RUSTFLAGS
start=$SECONDS
cargo build --release --locked -p "$app" --target "$target" 2>&1 | tee "$out/$arm.log"
elapsed=$((SECONDS-start))
binary="target/$target/release/$app.exe"
# Validate the unsigned executable without launching the Desktop UI.
"$PY" -B - "$binary" <<'PE'
import hashlib, struct, sys
with open(sys.argv[1], "rb") as file:
    header = file.read(64)
    assert header[:2] == b"MZ"
    file.seek(struct.unpack_from("<I", header, 60)[0])
    assert file.read(6) == b"PE\x00\x00\x64\x86"
    file.seek(0)
    print("Desktop PE x64 sha256", hashlib.file_digest(file, "sha256").hexdigest())
PE
printf '{"arm":"%s","compile_seconds":%d,"source":"%s","verified":true}\n' "$arm" "$elapsed" "$GITHUB_SHA" | tee "$out/$arm.json"
