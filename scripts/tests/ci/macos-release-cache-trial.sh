#!/usr/bin/env bash
set -euo pipefail

[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted && "${RUNNER_OS:-}" == macOS ]]
[[ "$PWD" == "$(cd -- "$GITHUB_WORKSPACE" && pwd -P)" && ! -L target ]]
app=vibeface-core
target=aarch64-apple-darwin
[[ "$(git rev-parse HEAD)" == "$GITHUB_SHA" && "$(rustc -vV | sed -n 's/^host: //p')" == "$target" ]]

arm=$1
case "$arm" in
  seed) ;;
  cold) [[ ! -e target ]] ;;
  warm) [[ "${EXACT_CACHE_HIT:-}" == true && -d target ]] ;;
  *) exit 2 ;;
esac
# The pair must start each arm from a different fresh target directory state
# at the same path. Only the trial's disposable macOS runner is cleaned.
if [[ "$arm" != seed ]]; then
  trap 'rm -rf -- "$PWD/target"' EXIT
fi

out="$PWD/.artifacts/macos-release-cache"
mkdir -p "$out"
export CARGO_INCREMENTAL=0 CARGO_TERM_COLOR=never
python_bin="$(command -v python3 || command -v python)"
CARGO_ENCODED_RUSTFLAGS="$("$python_bin" -B scripts/release-rustflags.py)"
export CARGO_ENCODED_RUSTFLAGS
start=$SECONDS
cargo build --release --locked -p "$app" --target "$target" 2>&1 | tee "$out/$arm.log"
elapsed=$((SECONDS-start))
binary="target/$target/release/$app"
[[ "$(lipo -archs "$binary")" == arm64 ]]
otool -L "$binary" > "$out/$arm.macho.txt"
expected="$("$python_bin" -B -c 'import tomllib; print(tomllib.load(open("apps/core/Cargo.toml", "rb"))["package"]["version"])')"
[[ "$("$binary" --version)" == "$app $expected" ]]
printf '{"arm":"%s","compile_seconds":%d,"source":"%s","verified":true}\n' "$arm" "$elapsed" "$GITHUB_SHA" | tee "$out/$arm.json"
