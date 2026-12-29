#!/usr/bin/env bash
# Runs helper.sh or personal.sh, and starts it over when the emulator lost its connection. Some
# emulators on GitHub do that in the middle of a stream: see "Emulator tests" in
# docs/development.md. adb then ends with 255, and so does the script. Both scripts clear the
# phone first, so they can start over, three times in all. Every other failure counts at once.
# Usage: again.sh <script> <serial> [args…]
set -euo pipefail
SCRIPT="$1"
shift
S="$1"
ADB="${ADB:-adb}"
# shellcheck source=tests/emulator/personal_lib.sh
. "$(dirname "$0")/personal_lib.sh"
only_emulator "$S"
for try in 1 2 3; do
  code=0
  "$SCRIPT" "$@" || code=$?
  [ "$code" = 255 ] || exit "$code"
  echo "$S lost its connection during $SCRIPT (try $try)"
  [ -z "${GITHUB_ACTIONS:-}" ] || echo "::warning title=Emulator lost its connection::$SCRIPT, try $try"
  wait_for_shell "$S"
  # The script could not do this without a connection.
  stop_helper "$S"
done
exit "$code"
