#!/usr/bin/env bash
set -euo pipefail

# Foojay resolves during settings evaluation, before Gradle starts any build task.
log=$(mktemp "${RUNNER_TEMP:?}/gradle-settings.XXXXXX")
trap 'rm -f "$log"' EXIT
if ./gradlew "$@" 2>&1 | tee "$log"; then
  exit 0
else
  result=$?
fi
if ! grep -Eq "Plugin .*org[.]gradle[.]toolchains[.]foojay-resolver-convention.*was not found" "$log" ||
   grep -q '^> Task ' "$log"; then
  exit "$result"
fi
echo 'Foojay plugin lookup failed before task execution. Retrying once.'
sleep 5
./gradlew "$@"
