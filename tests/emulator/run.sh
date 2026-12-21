#!/usr/bin/env bash
# End-to-end: seed → backup → verify → wipe → restore → compare. Usage: run.sh <serial> <phonehop>
set -euo pipefail
S="$1"
PH="$2"
ADB="${ADB:-adb}"
R=/storage/emulated/0
OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT

sh_phone() { "$ADB" -s "$S" shell "$1"; }

seed() {
  sh_phone "rm -rf '$R/DCIM/Camera' '$R/Download/ph e2e' '$R/Pictures/.thumbnails'"
  sh_phone "mkdir -p '$R/DCIM/Camera' '$R/Download/ph e2e' '$R/Pictures/.thumbnails'"
  printf 'jpeg-a' > "$OUT/a.jpg"
  head -c 3000000 /dev/urandom > "$OUT/big.bin"
  "$ADB" -s "$S" push "$OUT/a.jpg" "$R/DCIM/Camera/e2e photo.jpg" >/dev/null
  "$ADB" -s "$S" push "$OUT/big.bin" "$R/Download/ph e2e/big file.bin" >/dev/null
  "$ADB" -s "$S" push "$OUT/a.jpg" "$R/Pictures/.thumbnails/t.jpg" >/dev/null
  sh_phone "touch -d 2020-01-02T03:04:05 '$R/DCIM/Camera/e2e photo.jpg' '$R/Download/ph e2e/big file.bin'"
}

listing() {
  sh_phone "find '$R/DCIM/Camera' '$R/Download/ph e2e' -type f -exec stat -c '%s %Y %n' {} + | sort"
}

wipe() {
  sh_phone "rm -rf '$R/DCIM/Camera' '$R/Download/ph e2e' '$R/Pictures/.thumbnails'"
}

round_trip() {
  local label="$1"; shift
  seed
  listing > "$OUT/before.txt"
  "$PH" backup -d "$S" --to "$OUT/$label" "$@"
  local B
  B="$(ls -d "$OUT/$label"/phonehop_*)"
  "$PH" verify "$B"
  wipe
  "$PH" restore -d "$S" --yes "$B"
  listing > "$OUT/after.txt"
  diff "$OUT/before.txt" "$OUT/after.txt"
  if sh_phone "ls '$R/Pictures/.thumbnails' 2>/dev/null" | grep -q t.jpg; then
    echo "FAIL: .thumbnails was restored"; exit 1
  fi
  sh_phone "content query --uri content://media/external/images/media --projection _display_name" | grep -q "e2e photo.jpg"
  echo "round trip '$label' OK"
}

round_trip plain --no-encrypt
export PHONEHOP_PASSWORD="e2e secret"
round_trip encrypted
unset PHONEHOP_PASSWORD
wipe
echo "E2E OK"
