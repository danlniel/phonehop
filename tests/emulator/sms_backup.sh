#!/usr/bin/env bash
# Made-up files of SMS Backup & Restore go to a real Android, and a second time nothing is added.
# Usage: sms_backup.sh emulator-5554 <phonehop> <made_up_sms_backup>
# It DELETES the contacts, calls, messages and events of that emulator.
set -euo pipefail
S="$1"
PH="$2"
MAKE="$3"
ADB="${ADB:-adb}"
# shellcheck source=tests/emulator/personal_lib.sh
. "$(dirname "$0")/personal_lib.sh"
only_emulator "$S"
OUT="$(mktemp -d)"
export PHONEHOP_STATE_DIR="$OUT/state"
trap 'stop_helper "$S"; rm -rf "$OUT"' EXIT
COUNT=40
PICTURES=10

wait_for_shell "$S"
KINDS=()
while read -r kind; do
  case "$kind" in messages | calls) KINDS+=("$kind") ;; esac
done <<<"$(kinds "$S")"
"$MAKE" "$OUT/files" "$COUNT" "$PICTURES"

echo "== an export needs no phone"
"$PH" --json export --to "$OUT/pages" "$OUT/files" > "$OUT/export.json"
expect "$OUT/export.json" messages "$((COUNT + PICTURES)) messages"
expect "$OUT/export.json" calls "$COUNT calls"

if [ "${#KINDS[@]}" = 0 ]; then
  echo "== this Android takes neither messages nor calls, and phonehop says so"
  if "$PH" restore -d "$S" --yes "$OUT/files" > "$OUT/no.txt" 2>&1; then
    fail "a restore to this Android says that it worked"
  fi
  grep -q "Needs Android 12 or newer" "$OUT/no.txt" || fail "$(cat "$OUT/no.txt")"
  echo "SMS BACKUP E2E OK (API $(sdk "$S"): locked)"
  exit 0
fi

wipe_personal "$S"
echo "== the files go to the empty phone"
"$PH" --json restore -d "$S" --yes "$OUT/files" > "$OUT/first.json"
nothing_left "$S"
for kind in "${KINDS[@]}"; do
  expect "$OUT/first.json" "$kind" "$(entries "$kind" "$(made "$kind")") added"
done
if [[ " ${KINDS[*]} " == *" messages "* ]]; then
  export_personal "$S" "$OUT/there" messages
  grep -aq "made-up picture 3" "$OUT/there/messages" || fail "a picture is not on the phone"
  text="$(on "$S" "content query --uri content://sms --projection body:date:type --where \"address='+15550000001'\"")"
  grep -q "Text 1 😀" <<<"$text" || fail "the emoji of a text: $text"
  grep -q "date=1767229260000, type=2" <<<"$text" || fail "the time of a text: $text"
fi

echo "== again, with the file of the night before: nothing new"
"$MAKE" "$OUT/before" 30 5
mv "$OUT/before/sms-20260101020000.xml" "$OUT/files/sms-20251231020000.xml"
"$PH" --json restore -d "$S" --yes "$OUT/files" > "$OUT/again.json"
nothing_left "$S"
for kind in "${KINDS[@]}"; do
  expect "$OUT/again.json" "$kind" "$(entries "$kind" 0) added, $(made "$kind") already on the phone"
done
if compgen -G "$OUT/state/iphone/*/" > /dev/null; then fail "something is left on the computer"; fi

wipe_personal "$S"
echo "SMS BACKUP E2E OK (API $(sdk "$S"): ${KINDS[*]})"
