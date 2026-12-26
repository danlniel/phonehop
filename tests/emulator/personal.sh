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
# How many of a kind `seed_personal` makes. The cancelled dates of the weekly event are not
# events of their own, but its moved date is.
made() { if [ "$1" = messages ]; then echo $((COUNT + PICTURES)); else echo "$COUNT"; fi; }

answer() { # answer EVENTS.json KIND → what a restore says about it
  python3 - "$1" "$2" <<'PY'
import json, sys
for line in open(sys.argv[1], encoding="utf-8"):
    e = json.loads(line)
    if e.get("event") == "item_finished" and e["report"]["item"] == sys.argv[2]:
        print(e["report"].get("detail") or e["report"])
PY
}
expect() { # expect EVENTS.json KIND TEXT: a restore says exactly this about a kind
  local says
  says="$(answer "$1" "$2")"
  [ "$says" = "$3" ] || fail "$2: '$says' instead of '$3'"
  echo "   $says"
}
# The words of the reports: "40 contacts", "1 call".
entries() { case "$1" in calendar) echo "$2 events" ;; *) echo "$2 $1" ;; esac; }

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
killed_and_again contacts content://com.android.contacts/raw_contacts 600 0
# The helper writes texts after the pictures, so the pictures show how far it is.
if [ "$SDK" -ge 29 ]; then killed_and_again messages content://mms 20 100; fi
wipe_personal "$S"
echo "PERSONAL E2E OK (API $SDK: $ONLY)"
