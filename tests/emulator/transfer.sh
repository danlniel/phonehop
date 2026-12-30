#!/usr/bin/env bash
# Phone → phone end-to-end on two emulators. Usage: transfer.sh <old> <new> <phonehop>
# Needs what apps.sh needs (ANDROID_HOME with build-tools, a JDK). The first part runs without
# root; the phones get `adb root` for the app data part.
# It DELETES the contacts, calls, messages and events of both emulators.
set -euo pipefail
OLD="$1"
NEW="$2"
PH="$3"
ADB="${ADB:-adb}"
PKG=org.phonehop.e2e
R=/storage/emulated/0
MEDIA="Android/media/$PKG"
HERE="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=tests/emulator/personal_lib.sh
. "$HERE/personal_lib.sh"
only_emulator "$OLD"
only_emulator "$NEW"
wait_for_emulator "$OLD"
wait_for_emulator "$NEW"
OUT="$(mktemp -d)"
trap 'stop_helper "$OLD"; stop_helper "$NEW"; rm -rf "$OUT"' EXIT
export PHONEHOP_STATE_DIR="$OUT/state"

move() { "$PH" transfer --from "$OLD" --to "$NEW" --yes "$@"; }

wait_for_storage() {
  local i
  for i in $(seq 0 60); do
    if on "$1" "mkdir -p $R/DCIM && touch $R/DCIM/.probe && rm $R/DCIM/.probe && echo ok" 2>/dev/null | grep -q ok; then
      return 0
    fi
    sleep 2
  done
  fail "shared storage of $1 is not writable after 120 s"
}

# adbd restarts for this, so the phone is away for a moment. Not wait-for-device: it has no time
# limit.
adb_as() { # adb_as SERIAL root|unroot UID
  local i
  "$ADB" -s "$1" "$2" >/dev/null 2>&1 || true
  for i in $(seq 0 60); do
    if [ "$(on "$1" "id -u" 2>/dev/null)" = "$3" ]; then return 0; fi
    sleep 1
  done
  fail "adbd of $1 did not come back after adb $2 within 60 s"
}

# Android can write a thumbnail into a folder, or remove an app's folder, while `rm` runs.
remove() { # remove SERIAL FOLDERS
  local i
  for i in 1 2 3 4 5; do
    if on "$1" "rm -rf $2"; then return 0; fi
    sleep 1
  done
  fail "could not remove $2 from $1 in 5 tries"
}

# Name, size and date of each file a move must bring, app media included.
listing() {
  on "$1" "cd $R && find DCIM/Camera 'Download/ph e2e' '$MEDIA' -type f -exec stat -c '%s %Y %n' {} + 2>/dev/null | sort"
}

seed() {
  head -c 200000 /dev/urandom > "$OUT/a.jpg"
  head -c 60000000 /dev/urandom > "$OUT/big.mp4"
  head -c 30000 /dev/urandom > "$OUT/voice.opus"
  local s
  for s in "$OLD" "$NEW"; do
    on "$s" "pm uninstall $PKG" >/dev/null || true
    remove "$s" "$R/DCIM/Camera '$R/Download/ph e2e' '$R/$MEDIA'"
  done
  on "$OLD" "mkdir -p $R/DCIM/Camera '$R/Download/ph e2e'"
  "$ADB" -s "$OLD" push "$OUT/a.jpg" "$R/DCIM/Camera/e2e photo.jpg" >/dev/null
  "$ADB" -s "$OLD" push "$OUT/big.mp4" "$R/DCIM/Camera/big.mp4" >/dev/null
  "$ADB" -s "$OLD" push "$OUT/a.jpg" "$R/Download/ph e2e/it's [1].bin" >/dev/null
  "$HERE/build-test-apk.sh" "$OUT/apk" 1 "$OUT/e2e.jks" >/dev/null
  "$ADB" -s "$OLD" install-multiple -r "$OUT/apk/base.apk" "$OUT/apk/split_config.de.apk" >/dev/null
  on "$OLD" "pm grant $PKG android.permission.CAMERA"
  # App media: its folder belongs to the app, so it comes after the install.
  on "$OLD" "mkdir -p '$R/$MEDIA/e2e notes'"
  "$ADB" -s "$OLD" push "$OUT/voice.opus" "$R/$MEDIA/e2e notes/voice 1.opus" >/dev/null
  on "$OLD" "find $R/DCIM/Camera '$R/Download/ph e2e' '$R/$MEDIA' -type f -exec touch -d 2020-01-02T03:04:05 {} +"
  wipe_personal "$OLD"
  wipe_personal "$NEW"
  seed_personal "$OLD" 40 10 "${KINDS[@]}"
  export_personal "$OLD" "$OUT/people-old" "${KINDS[@]}"
}

same_files() {
  listing "$OLD" > "$OUT/old.txt"
  listing "$NEW" > "$OUT/new.txt"
  [ "$(wc -l < "$OUT/old.txt" | tr -d ' ')" = 4 ] || fail "the old phone does not have its 4 files"
  diff "$OUT/old.txt" "$OUT/new.txt" || fail "names, sizes or dates differ after $1"
}

# Contacts, calls, messages and calendar: the new phone has the old one's, each once, and the old
# phone is as before.
same_people() {
  local s
  for s in "$OLD" "$NEW"; do
    nothing_left "$s"
    export_personal "$s" "$OUT/people" "${KINDS[@]}"
    same_personal "$OUT/people-old" "$OUT/people" "${KINDS[@]}" || fail "$s: people differ after $1"
  done
}

app_moved() {
  [ "$(on "$NEW" "pm path $PKG" | grep -c '^package:')" = 2 ] || fail "base and split are not both on the new phone"
  # Not `grep -q` on a pipe: with pipefail it can end dumpsys early and count as a failure.
  local d
  d=$(on "$NEW" "dumpsys package $PKG")
  grep -q "android.permission.CAMERA: granted=true" <<<"$d" || fail "CAMERA is not granted on the new phone"
}

# An open note means that phonehop left something on the phone that it has to undo.
nothing_left_open() {
  "$PH" check -d "$1" > "$OUT/check.txt" 2>&1 || { cat "$OUT/check.txt"; fail "phonehop check -d $1"; }
  ! grep -i "note:" "$OUT/check.txt" || fail "something was left open on $1"
}

adb_as "$OLD" unroot 2000
adb_as "$NEW" unroot 2000
wait_for_storage "$OLD"
wait_for_storage "$NEW"
# The new phone of each pair can take what the old one gives.
KINDS=()
while read -r kind; do KINDS+=("$kind"); done <<<"$(kinds "$OLD")"
echo "== the old phone gets files, an app and: ${KINDS[*]}"
seed

echo "== a preview moves nothing"
"$PH" check --from "$OLD" --to "$NEW" > "$OUT/preview.txt"
cat "$OUT/preview.txt"
grep -q "Nothing was moved" "$OUT/preview.txt" || fail "no preview"
grep -q " 40 contacts" "$OUT/preview.txt" || fail "the preview does not count the contacts"
nothing_left "$OLD"
nothing_left "$NEW"
[ -z "$(listing "$NEW")" ] || fail "the preview changed the new phone"

echo "== everything, not rooted"
BEGAN=$(date +%s)
move
echo "   took $(($(date +%s) - BEGAN)) s for about 60 MB"
same_files "the first transfer"
same_people "the first transfer"
app_moved

echo "== again: nothing is sent twice"
move --json > "$OUT/again.json" || { cat "$OUT/again.json"; fail "the second run"; }
tail -1 "$OUT/again.json" | grep -q '"event":"finished"' || fail "the second run did not finish"
grep -q '"0 files moved (0.0 MB), 2 already there' "$OUT/again.json" || { cat "$OUT/again.json"; fail "the second run sent photos again"; }
for kind in "${KINDS[@]}"; do
  case "$kind" in calendar) WORD=events ;; *) WORD="$kind" ;; esac
  grep -q "\"0 $WORD added, [0-9]* already on the phone\"" "$OUT/again.json" ||
    { cat "$OUT/again.json"; fail "the second run added $kind again"; }
done
same_people "the second transfer"

echo "== only what is missing: the old phone's tar is given those files by name"
on "$NEW" "rm '$R/DCIM/Camera/e2e photo.jpg' '$R/Download/ph e2e/it'\\''s [1].bin'"
move --only photos,files,appmedia
same_files "sending the missing files"

echo "== --overwrite: another version on the new phone is replaced"
on "$NEW" "echo changed > '$R/Download/ph e2e/it'\\''s [1].bin'"
move --only files --overwrite
same_files "replacing a file"

echo "== cut in the middle, then finished by the next run"
remove "$NEW" "$R/DCIM/Camera"
"$PH" transfer --from "$OLD" --to "$NEW" --yes --only photos > "$OUT/cut.log" 2>&1 &
PID=$!
for _ in $(seq 0 200); do
  if [ "$(on "$NEW" "ls $R/DCIM/Camera 2>/dev/null" | wc -l | tr -d ' ')" != 0 ]; then break; fi
  sleep 0.1
done
kill -9 "$PID" 2>/dev/null || true
CODE=0
wait "$PID" 2>/dev/null || CODE=$?
if [ "$CODE" = 137 ]; then
  echo "   killed; the new phone has: $(on "$NEW" "cd $R/DCIM/Camera && stat -c '%s %n' *" | paste -s -d ';' -)"
else
  cat "$OUT/cut.log"
  [ "$CODE" = 0 ] || fail "the transfer ended with $CODE before it was killed"
  echo "   NOT CHECKED: it was faster than the kill"
fi
move --only photos
same_files "a transfer that was killed"

# From Android 11 on, shared storage refuses new files with a `:` in their path.
ODD="$R/Download/ph odd"
if [ "$(on "$OLD" "getprop ro.build.version.sdk")" -lt 30 ]; then
  echo "== names that the new phone refuses"
  remove "$NEW" "'$ODD'*"
  on "$OLD" "mkdir -p '$ODD: 1' && echo 1 > '$ODD: 1/a:b.txt' && echo 2 > '$ODD: 1/a_b.txt'"
  for MOVED in 2 0; do
    move --only files > "$OUT/odd.log" 2>&1 || { cat "$OUT/odd.log"; fail "a move of odd names"; }
    cat "$OUT/odd.log"
    grep -q "files:Download  *$MOVED files moved" "$OUT/odd.log" || fail "not $MOVED files moved"
    grep -q 'ph odd: 1/a:b.txt is now .*ph odd_ 1-.*/a_b-.*\.txt: ' "$OUT/odd.log" || fail "the report does not name the new name"
    [ "$(on "$NEW" "cat '${ODD}_ 1-'*/a_b-*.txt '${ODD}_ 1-'*/a_b.txt" | tr -d '\r' | paste -s -d ' ' -)" = "1 2" ] ||
      fail "the files with new names are not on the new phone"
  done
  remove "$OLD" "'$ODD'*"
  remove "$NEW" "'$ODD'*"
fi

echo "== with a copy, which the new phone is restored from"
on "$NEW" "rm $R/DCIM/Camera/big.mp4"
move --keep-copy "$OUT/copy" --no-encrypt --only photos,files
"$PH" verify "$OUT"/copy/phonehop_*
same_files "a transfer with a copy"

echo "== app data, both rooted"
adb_as "$OLD" root 0
adb_as "$NEW" root 0
wait_for_storage "$OLD"
wait_for_storage "$NEW"
on "$OLD" "run-as $PKG sh -c 'mkdir -p files && echo moved > files/hello.txt'"
move --only apps,appdata --apps "$PKG"
[ "$(on "$NEW" "run-as $PKG cat files/hello.txt")" = moved ] || fail "the app's data did not arrive"
DIR="/data/data/$PKG/files"
[ "$(on "$NEW" "stat -c %u $DIR")" = "$(on "$NEW" "stat -c %u $DIR/hello.txt")" ] || fail "wrong owner"
A=$(on "$NEW" "ls -dZ $DIR" | awk '{print $1}')
B=$(on "$NEW" "ls -dZ $DIR/hello.txt" | awk '{print $1}')
[ "$A" = "$B" ] || fail "wrong SELinux label: $B, its folder has $A"
nothing_left_open "$OLD"
nothing_left_open "$NEW"
LEFT=$(find "$PHONEHOP_STATE_DIR/transfer" -type f 2>/dev/null || true)
[ -z "$LEFT" ] || fail "the moves left files on the computer: $LEFT"
adb_as "$OLD" unroot 2000
adb_as "$NEW" unroot 2000
echo "TRANSFER E2E OK"
