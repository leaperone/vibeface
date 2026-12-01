#!/usr/bin/env bash
set -euo pipefail

[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted ]]
[[ "$PWD" == "$GITHUB_WORKSPACE" && "${EXACT_CACHE_HIT:-}" == true ]]
[[ -d target && ! -L target && ! -e .cargo/config && ! -e .cargo/config.toml ]]

case "${TEST_SCOPE:-core}" in
  core) report="$PWD/.artifacts/core-test-opt-trial"; packages=(vibeface-core) ;;
  full)
    report="$PWD/.artifacts/full-rust-test-opt-trial"
    packages=(vibeface-protocol vibeface-bridge vibeface-secure vibeface-client vibeface-core
              vibeface-control vibeface vibeface-secure-ffi vibeface-native-transport vibeface-delivery)
    ;;
  *) exit 2 ;;
esac
mkdir -p "$report" .cargo
# Each arm gets a fresh restoration of the same cache at the same absolute path.
cleanup() {
  rm -f -- "$PWD/.cargo/config.toml"
  rm -rf -- "$PWD/target"
}
trap cleanup EXIT
case "$ARM" in
  default) ;;
  core-opt0) printf '[profile.test.package.vibeface-core]\nopt-level = 0\n' > .cargo/config.toml ;;
  *) exit 2 ;;
esac

export CARGO_TARGET_DIR="$PWD/target" CARGO_BUILD_BUILD_DIR="$PWD/target"
export CARGO_INCREMENTAL=0 CARGO_TERM_COLOR=never
/usr/bin/time -v -o "$report/$ARM.resources.txt" \
  python3 -B scripts/ci.py test --tier fast --packages "${packages[@]}" \
  --timings-file "$report/$ARM.timing.json" 2>&1 | tee "$report/$ARM.log"
