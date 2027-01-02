#!/usr/bin/env bash
# Contacts, calls, messages and calendar: back up → wipe → restore → restore again.
# Usage: personal.sh emulator-5554 <phonehop>
# It DELETES the contacts, calls, messages and events of that emulator.
set -euo pipefail
S="$1"
PH="$2"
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
SDK="$(sdk "$S")"
KINDS=()
while read -r kind; do KINDS+=("$kind"); done <<<"$(kinds "$S")"
ONLY="$(IFS=,; echo "${KINDS[*]}")"
wipe_personal "$S"
seed_personal "$S" "$COUNT" "$PICTURES" "${KINDS[@]}"
export_personal "$S" "$OUT/before" "${KINDS[@]}"

echo "== check counts them, and leaves nothing on the phone"
"$PH" --json check -d "$S" > "$OUT/check.json"
python3 - "$OUT/check.json" "$COUNT" "$PICTURES" "${KINDS[@]}" <<'PY'
import json, sys
path, count, pictures, *kinds = sys.argv[1:]
states = {c["category"]: c for c in json.load(open(path, encoding="utf-8"))["categories"]}
want = {kind: (int(count), 0) for kind in kinds}
if "messages" in want:
    want["messages"] = (int(count) + int(pictures), 0)
got = {k: (states[k].get("count"), states[k].get("count_in_accounts")) for k in kinds}
if got != want:
    sys.exit(f"check counted {got}, not {want}")
for kind in {"contacts", "calls", "calendar", "messages"} - set(kinds):
    if "count" in states[kind] or states[kind]["availability"]["state"] != "locked":
        sys.exit(f"{kind} is locked on this Android, but check says {states[kind]}")
print("  ", ", ".join(f"{k} {n}" for k, (n, _) in got.items()))
PY
nothing_left "$S"
if [ "$SDK" -lt 31 ]; then
  "$PH" check -d "$S" > "$OUT/check.txt"
  grep -i "call history" "$OUT/check.txt" > "$OUT/calls.txt" || fail "check does not name the call history"
  grep -q "Android 12" "$OUT/calls.txt" || fail "check does not say why calls are locked: $(cat "$OUT/calls.txt")"
fi

echo "== backup of $ONLY, encrypted"
(umask 077 && printf 'e2e password\n' > "$OUT/pw")
"$PH" backup -d "$S" --to "$OUT/backups" --only "$ONLY" --password-file "$OUT/pw"
nothing_left "$S"
BACKUP="$(echo "$OUT"/backups/phonehop_*)"
"$PH" verify --password-file "$OUT/pw" "$BACKUP"
"$PH" inspect --password-file "$OUT/pw" "$BACKUP" > "$OUT/inspect.txt"
for kind in "${KINDS[@]}"; do
  grep -q " $(entries "$kind" "$(made "$kind")")\$" "$OUT/inspect.txt" ||
    fail "inspect does not count the $kind: $(cat "$OUT/inspect.txt")"
done
if grep -raq "+1555000" "$BACKUP"; then fail "a phone number is readable in the backup's folder"; fi

echo "== export: every entry is in a file that other programs read"
"$PH" --json export --to "$OUT/exports" --password-file "$OUT/pw" "$BACKUP" > "$OUT/export.json"
for kind in "${KINDS[@]}"; do
  expect "$OUT/export.json" "$kind" "$(entries "$kind" "$(made "$kind")")"
done
python3 - "$(echo "$OUT"/exports/*_export)" "$COUNT" "$PICTURES" "${KINDS[@]}" <<'PY'
import pathlib, sys
folder, count, pictures, *kinds = sys.argv[1:]
folder, count, pictures = pathlib.Path(folder), int(count), int(pictures)
def found(pattern, text):
    return sum(f.read_text(encoding="utf-8").count(text) for f in folder.glob(pattern))
want = {"contacts": ("Contacts/*.vcf", "BEGIN:VCARD", count),
        "calendar": ("Calendar/*.ics", "BEGIN:VEVENT", count),
        "calls": ("Calls.html", "<tr><td>", count),
        "messages": ("Messages/*.html", '<li class="', count + pictures)}
for kind in kinds:
    pattern, text, n = want[kind]
    if (got := found(pattern, text)) != n:
        sys.exit(f"{pattern} has {got} {kind}, not {n}")
files = list(folder.glob("Messages/files/*.png"))
if "messages" in kinds and len(files) != pictures:
    sys.exit(f"{len(files)} pictures, not {pictures}")
if any(f.read_bytes()[:4] != b"\x89PNG" for f in files):
    sys.exit("a picture is damaged")
if not (folder / "README.txt").is_file():
    sys.exit("no README.txt")
print("  ", ", ".join(sorted(p.name for p in folder.iterdir())))
PY

echo "== restore to the empty phone: what was there before is there again"
wipe_personal "$S"
"$PH" --json restore -d "$S" --yes --password-file "$OUT/pw" "$BACKUP" > "$OUT/restore.json"
nothing_left "$S"
for kind in "${KINDS[@]}"; do
  expect "$OUT/restore.json" "$kind" "$(entries "$kind" "$(made "$kind")") added"
done
export_personal "$S" "$OUT/after" "${KINDS[@]}"
same_personal "$OUT/before" "$OUT/after" "${KINDS[@]}"

echo "== again: nothing new"
"$PH" --json restore -d "$S" --yes --password-file "$OUT/pw" "$BACKUP" > "$OUT/again.json"
nothing_left "$S"
for kind in "${KINDS[@]}"; do
  expect "$OUT/again.json" "$kind" "$(entries "$kind" 0) added, $(made "$kind") already on the phone"
done
export_personal "$S" "$OUT/again" "${KINDS[@]}"
same_personal "$OUT/after" "$OUT/again" "${KINDS[@]}"

# Makers keep the phone's own contacts under account names of their own, and a SIM has one, too. No
# sign-in brings those back. Contacts of an account that something on the phone syncs do come back.
echo "== contacts under a maker's name, of a SIM and of an account; a time that comes twice a year"
contact_of() { # contact_of ACCOUNT_TYPE NAME NUMBER
  local raw="content://com.android.contacts/raw_contacts" id row="vnd.android.cursor.item"
  on "$S" "content insert --uri '$raw?caller_is_syncadapter=true' --bind account_type:s:$1 --bind account_name:s:e2e"
  id="$(on "$S" "content query --uri $raw --projection _id --where \"account_type='$1' AND deleted=0\"" | sed -n 's/.* _id=//p' | tail -1)"
  [ -n "$id" ] || fail "no contact of $1 was made"
  on "$S" "content insert --uri content://com.android.contacts/data --bind raw_contact_id:i:$id --bind mimetype:s:$row/name --bind data1:s:$2"
  on "$S" "content insert --uri content://com.android.contacts/data --bind raw_contact_id:i:$id --bind mimetype:s:$row/phone_v2 --bind data1:s:$3"
}
# 25 October 2026 has 2:30 twice in Berlin: at 0:30 and at 1:30 UTC.
EVENTS="content://com.android.calendar/events"
times() { # times COLUMN WHERE: the events' times in one line
  on "$S" "content query --uri $EVENTS --projection $1 --where \"$2 AND deleted=0\" --sort $1" | sed -n "s/.*$1=//p" | paste -s -d ' ' -
}
twice() { times dtstart "title='Twice'"; }
# weekly TITLE START INSTANCE MOVED_TO: a weekly event in Berlin, and one of its dates changed
weekly() {
  local id new="content insert --uri $EVENTS --bind calendar_id:i:$CALENDAR --bind title:s:$1 --bind eventTimezone:s:Europe/Berlin"
  on "$S" "$new --bind dtstart:l:$2 --bind duration:s:P3600S --bind 'rrule:s:FREQ=WEEKLY;COUNT=4'"
  id="$(on "$S" "content query --uri $EVENTS --projection _id --where \"title='$1' AND deleted=0\"" | sed -n 's/.* _id=//p')"
  on "$S" "$new --bind dtstart:l:$4 --bind dtend:l:$(($4 + 3600000)) --bind original_id:i:$id --bind originalInstanceTime:l:$3 --bind originalAllDay:i:0"
}
# The dates that were changed: 25 October, 2:30 for the first time and 9:00.
CHANGED="1792888200000 1792915200000"
changed() { times originalInstanceTime "original_id IS NOT NULL"; }
start_helper "$S"
helper "$S" export contacts no-files </dev/null | head -1 > "$OUT/about"
stop_helper "$S"
echo "   $(cat "$OUT/about")"
CALENDAR="$(on "$S" "content query --uri content://com.android.calendar/calendars --projection _id --where \"calendar_displayName='phonehop e2e'\"" | sed -n 's/.* _id=//p' | head -1)"
wipe_personal "$S"
contact_of com.android.huawei.phone Ada +15550000001
contact_of com.android.huawei.sim Bob +15550000002
ACCOUNT=""
if grep -q '"synced":\[[^]]*"com.google"' "$OUT/about"; then
  contact_of com.google Cem +15550000003
  ACCOUNT="; 1 of an account comes back when you sign in to it"
fi
for start in 1792888200000 1792891800000; do
  on "$S" "content insert --uri content://com.android.calendar/events --bind calendar_id:i:$CALENDAR --bind title:s:Twice --bind dtstart:l:$start --bind dtend:l:$((start + 900000)) --bind eventTimezone:s:Europe/Berlin"
done
[ "$(twice)" = "1792888200000 1792891800000" ] || fail "the two events are at: $(twice)"
weekly Morning 1792306800000 1792915200000 1792888200000 # from 9:00 to 2:30, the first of the two
weekly Night 1792283400000 1792888200000 1792918800000   # from there to 10:00
[ "$(changed)" = "$CHANGED" ] || fail "the changed dates are: $(changed)"
"$PH" --json check -d "$S" > "$OUT/check.json"
python3 - "$OUT/check.json" "${ACCOUNT:+1}" <<'PY'
import json, sys
state = next(c for c in json.load(open(sys.argv[1]))["categories"] if c["category"] == "contacts")
if (got := (state["count"], state["count_in_accounts"])) != (2, int(sys.argv[2] or 0)):
    sys.exit(f"check counted {got}")
PY
"$PH" --json backup -d "$S" --to "$OUT/makers" --only contacts,calendar --no-encrypt > /dev/null
wipe_personal "$S"
contact_of vnd.sec.contact.sim Bob +15550000002 # the SIM has come along
"$PH" --json restore -d "$S" --yes "$OUT/makers"/phonehop_* > "$OUT/makers.json"
expect "$OUT/makers.json" contacts "1 contact added, 1 already on the phone$ACCOUNT"
expect "$OUT/makers.json" calendar "6 events added"
[ "$(twice)" = "1792888200000 1792891800000" ] || fail "after the restore the two events are at: $(twice)"
[ "$(changed)" = "$CHANGED" ] || fail "after the restore the changed dates are: $(changed)"
"$PH" --json restore -d "$S" --yes --only calendar "$OUT/makers"/phonehop_* > "$OUT/makers.json"
expect "$OUT/makers.json" calendar "0 events added, 6 already on the phone"
nothing_left "$S"

# phonehop is killed while the phone writes, and the same restore runs again at once. The phone's
# side of the first run still has entries that arrived, and goes on: they must not come twice.
killed_and_again() { # killed_and_again KIND URI COUNT PICTURES
  local kind="$1" uri="$2" backup pid code=0
  echo "== $kind: killed while the phone writes them, then run again at once: each is there once"
  wipe_personal "$S"
  seed_personal "$S" "$3" "$4" "$kind"
  export_personal "$S" "$OUT/many" "$kind"
  "$PH" --json backup -d "$S" --to "$OUT/many-$kind" --only "$kind" --no-encrypt > /dev/null
  backup="$(echo "$OUT/many-$kind"/phonehop_*)"
  wipe_personal "$S"
  "$PH" restore -d "$S" --yes --only "$kind" "$backup" > "$OUT/cut.log" 2>&1 &
  pid=$!
  rows() { on "$S" "content query --uri $uri --projection _id" | grep -c '^Row' || true; }
  for _ in $(seq 0 100); do
    if [ "$(rows)" != 0 ] || ! kill -0 "$pid" 2>/dev/null; then break; fi
    sleep 0.1
  done
  kill -9 "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || code=$?
  "$PH" --json restore -d "$S" --yes --only "$kind" "$backup" > "$OUT/rest.json"
  if [ "$code" = 137 ]; then
    echo "   killed, then: $(answer "$OUT/rest.json" "$kind")"
    if grep -q "still writing" "$OUT/rest.json"; then echo "   it waited for what the phone still wrote"; fi
  else
    cat "$OUT/cut.log"
    [ "$code" = 0 ] || fail "the restore ended with $code before it was killed"
    echo "   NOT CHECKED: it was faster than the kill"
  fi
  nothing_left "$S"
  export_personal "$S" "$OUT/cut" "$kind"
  same_personal "$OUT/many" "$OUT/cut" "$kind"
}
if [ "$SDK" -ge 29 ]; then
  # Google Messages lists an RCS group under its own name in Android's tables; its people are in
  # the addresses of its messages.
  echo "== an RCS group under its own name comes back as one conversation of its people"
  wipe_personal "$S"
  start_helper "$S"
  op "$S" WRITE_SMS allow
  ANSWER="$(data seed rcs_group | helper "$S" import messages)"
  stop_helper "$S"
  grep -q '"written":3,"failed":0' <<<"$ANSWER" || fail "an RCS group could not be made: $ANSWER"
  export_personal "$S" "$OUT/rcs-before" messages
  data conversations "$OUT/rcs-before/messages" abc123@rcs.google.com +15550000011,+15550000012
  "$PH" --json backup -d "$S" --to "$OUT/rcs" --only messages --no-encrypt > /dev/null
  wipe_personal "$S"
  "$PH" --json restore -d "$S" --yes "$OUT/rcs"/phonehop_* > "$OUT/rcs.json"
  expect "$OUT/rcs.json" messages "3 messages added"
  nothing_left "$S"
  export_personal "$S" "$OUT/rcs-after" messages
  data conversations "$OUT/rcs-after/messages" +15550000011,+15550000012
fi
killed_and_again contacts content://com.android.contacts/raw_contacts 600 0
# The helper writes texts after the pictures, so the pictures show how far it is.
if [ "$SDK" -ge 29 ]; then killed_and_again messages content://mms 20 100; fi
wipe_personal "$S"
echo "PERSONAL E2E OK (API $SDK: $ONLY)"
