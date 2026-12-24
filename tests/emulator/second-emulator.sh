#!/usr/bin/env bash
# Starts a second emulator beside the one CI's action runs, then a command with both serials.
# Usage: second-emulator.sh <api> <script> [args…]   → <script> emulator-5556 emulator-5554 args…
set -euo pipefail
API="$1"
shift
IMG="system-images;android-$API;google_apis;x86_64"
BIN="$ANDROID_HOME/cmdline-tools/latest/bin"
# Both tools look here. By themselves, avdmanager may use another folder than the emulator.
export ANDROID_AVD_HOME="${ANDROID_AVD_HOME:-$HOME/.android/avd}"
mkdir -p "$ANDROID_AVD_HOME"
df -h / | tail -1
yes | "$BIN/sdkmanager" --install "$IMG" >/dev/null || true
echo no | "$BIN/avdmanager" create avd -n old -k "$IMG" --force
"$ANDROID_HOME/emulator/emulator" -avd old -port 5556 -memory 2048 -cores 2 -partition-size 4096 \
  -no-window -no-audio -no-snapshot -no-boot-anim -gpu swiftshader_indirect -timezone Etc/UTC \
  > /tmp/old-emulator.log 2>&1 &
EMU=$!
trap 'adb -s emulator-5556 emu kill >/dev/null 2>&1 || true; wait "$EMU" 2>/dev/null || true' EXIT
for i in $(seq 0 150); do
  if [ "$(adb -s emulator-5556 shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ]; then
    echo "second emulator up after $((i * 2)) s"
    free -m | sed -n 2p
    SCRIPT="$1"
    shift
    "$SCRIPT" emulator-5556 emulator-5554 "$@"
    exit 0
  fi
  kill -0 "$EMU" 2>/dev/null || break
  sleep 2
done
echo "FAIL: the second emulator did not start" >&2
tail -30 /tmp/old-emulator.log >&2
exit 1
