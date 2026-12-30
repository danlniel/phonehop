#!/usr/bin/env bash
# The backup of a made-up iPhone goes to a real Android, and a second time nothing is added.
# Usage: iphone.sh emulator-5554 <phonehop> <made_up_iphone>
# It DELETES the contacts, calls, messages, events and some photos of that emulator.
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
DCIM=/sdcard/DCIM/100APPLE
HIDDEN="/sdcard/Pictures/iPhone hidden"

wait_for_shell "$S"
KINDS=()
while read -r kind; do KINDS+=("$kind"); done <<<"$(kinds "$S")"

(umask 077 && printf 'e2e password\n' > "$OUT/pw")
"$MAKE" "$OUT/iphone" "$COUNT" "$PICTURES" 'e2e password'
wipe_personal "$S"
on "$S" "rm -rf $DCIM '$HIDDEN'"

echo "== the iPhone backup goes to the empty phone"
"$PH" --json restore -d "$S" --yes --password-file "$OUT/pw" "$OUT/iphone" > "$OUT/first.json"
nothing_left "$S"
for kind in "${KINDS[@]}"; do
  expect "$OUT/first.json" "$kind" "$(entries "$kind" "$(made "$kind")") added"
done
photos="$(answer "$OUT/first.json" photos:DCIM)"
grep -q "^$COUNT files restored" <<<"$photos" || fail "photos: $photos"
[ "$(on "$S" "ls $DCIM | wc -l" | tr -d ' ')" = "$COUNT" ] || fail "not every photo is in $DCIM"
# The first photo was taken on 1 January 2026 at 1:00 UTC.
[ "$(on "$S" "stat -c %Y $DCIM/IMG_0001.PNG")" = 1767229200 ] || fail "a photo has lost its date"
names="$(on "$S" "content query --uri content://com.android.contacts/contacts --projection display_name")"
grep -q "Person 0001 Example" <<<"$names" || fail "Person 0001 is not in the contacts"
rule="$(on "$S" "content query --uri content://com.android.calendar/events --projection rrule --where \"title='Event 1' AND deleted=0\"")"
grep -q "BYDAY=FR;BYSETPOS=1" <<<"$rule" || fail "the first Friday of a month is: $rule"
if compgen -G "$OUT/state/iphone/*/" > /dev/null; then fail "something of the iPhone is left on the computer"; fi
if [[ " ${KINDS[*]} " == *" messages "* ]]; then
  # Android makes no file for a part of the type text/plain: such a one costs the whole message.
  export_personal "$S" "$OUT/there" messages
  grep -aq '"name":"notes.txt"' "$OUT/there/messages" || fail "the text file of a message has lost its name"
  grep -aq '^made-up notes$' "$OUT/there/messages" || fail "the text file of a message is not on the phone"
fi

echo "== again: nothing new"
"$PH" --json restore -d "$S" --yes --password-file "$OUT/pw" "$OUT/iphone" > "$OUT/again.json"
nothing_left "$S"
for kind in "${KINDS[@]}"; do
  expect "$OUT/again.json" "$kind" "$(entries "$kind" 0) added, $(made "$kind") already on the phone"
done
photos="$(answer "$OUT/again.json" photos:DCIM)"
grep -q "^0 files restored (0.0 MB), $COUNT already there" <<<"$photos" || fail "photos: $photos"

echo "== hidden photos, when chosen: on the phone, and not in the gallery"
"$PH" --json restore -d "$S" --yes --only photos --hidden-photos --password-file "$OUT/pw" "$OUT/iphone" > /dev/null
[ -n "$(on "$S" "ls '$HIDDEN/100APPLE'")" ] || fail "the hidden photo did not come"
gallery="$(on "$S" "content query --uri content://media/external/images/media --projection _data")"
grep -q "$DCIM/IMG_0001.PNG\|/DCIM/100APPLE/IMG_0001.PNG" <<<"$gallery" || fail "the gallery does not know the photos"
if grep -q "iPhone hidden" <<<"$gallery"; then fail "the gallery shows a hidden photo"; fi

wipe_personal "$S"
on "$S" "rm -rf $DCIM '$HIDDEN'"
echo "IPHONE E2E OK (API $(sdk "$S"): ${KINDS[*]} photos)"
