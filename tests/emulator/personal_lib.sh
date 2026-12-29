# shellcheck shell=bash
# Sourced by the other scripts: waiting for an emulator, and its contacts, calls, messages and
# events. Every function takes the serial first. Needs ADB, and `set -euo pipefail`.
LIB="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEX=/data/local/tmp/phonehop/helper.dex
# The same line as in phonehop (category/phone_data/helper.rs).
# shellcheck disable=SC2016  # for the phone's shell
START='export CLASSPATH="$1"; shift; exec app_process /system/bin org.phonehop.helper.Main "$@"'

on() { "$ADB" -s "$1" shell "$2" </dev/null | tr -d '\r'; }
fail() { echo "FAIL: $*" >&2; exit 1; }
data() { python3 "$LIB/personal_data.py" "$@"; }
only_emulator() {
  case "$1" in emulator-*) ;; *) echo "only for an emulator: this deletes personal data" >&2; exit 64 ;; esac
}
sdk() { on "$1" "getprop ro.build.version.sdk"; }

# Waits until the emulator is online and booted, before the first command of a script. Not
# wait-for-device: it has no time limit.
wait_for_emulator() {
  for _ in $(seq 0 120); do
    [ "$(on "$1" "getprop sys.boot_completed" 2>/dev/null)" = 1 ] && return 0
    sleep 1
  done
  fail "$1 is not online and booted within 120 s"
}

# The script before may have just restarted adbd (`adb unroot`). The helper runs as adb's shell,
# uid 2000.
wait_for_shell() {
  wait_for_emulator "$1"
  for _ in $(seq 0 60); do
    [ "$(on "$1" "id -u" 2>/dev/null)" = 2000 ] && return 0
    sleep 1
  done
  fail "no adb shell with uid 2000 on $1 within 60 s"
}

# What adb's shell can read and write on this Android version, one per line.
kinds() {
  local api
  api="$(sdk "$1")"
  echo contacts
  echo calendar
  if [ "$api" -ge 29 ]; then echo messages; fi
  if [ "$api" -ge 31 ]; then echo calls; fi
}

op() { on "$1" "appops set com.android.shell $2 $3"; }
# The mode as `appops get` gives it: "WRITE_SMS: allow; time=…", or "No operations." and
# "Default mode: ignore" when nobody set it. `appops set … default` is not the way back: it lets
# the shell write, because it holds the permission WRITE_SMS (Android 12+).
mode() {
  on "$1" "appops get com.android.shell $2" |
    sed -n "s/^$2: \([a-z]*\).*/\1/p; s/^Default mode: \([a-z]*\).*/\1/p" | head -1
}

start_helper() {
  on "$1" "mkdir -p /data/local/tmp/phonehop"
  "$ADB" -s "$1" push "$LIB/../../helper/helper.dex" "$DEX" >/dev/null
}
# `ignore`: what every untouched emulator says.
stop_helper() {
  op "$1" WRITE_SMS ignore || true
  on "$1" "rm -rf /data/local/tmp/phonehop" || true
}
helper() { # helper SERIAL ARGS… ; reads stdin for an import
  local s="$1"
  shift
  "$ADB" -s "$s" shell -T "sh -c '$START' sh $DEX $*"
}

wipe_personal() {
  local api
  api="$(sdk "$1")"
  on "$1" "content delete --uri 'content://com.android.contacts/raw_contacts?caller_is_syncadapter=true' --where '_id>0'"
  on "$1" "content delete --uri content://com.android.calendar/events --where '_id>0'"
  if [ "$api" -ge 31 ]; then on "$1" "content delete --uri content://call_log/calls --where '_id>0'"; fi
  if [ "$api" -ge 29 ]; then
    op "$1" WRITE_SMS allow
    on "$1" "content delete --uri content://sms --where '_id>0'"
    on "$1" "content delete --uri content://mms --where '_id>0'"
    op "$1" WRITE_SMS ignore
  fi
}

seed_personal() { # seed_personal SERIAL COUNT PICTURES KINDS…
  local s="$1" count="$2" pictures="$3" kind answer
  shift 3
  start_helper "$s"
  op "$s" WRITE_SMS allow
  for kind in "$@"; do
    answer="$(data seed "$kind" "$count" "$pictures" | helper "$s" import "$kind")"
    grep -q '"failed":0' <<<"$answer" || fail "$kind could not be made on $s: $answer"
  done
  stop_helper "$s"
}

export_personal() { # export_personal SERIAL FOLDER KINDS…
  local s="$1" folder="$2" kind
  shift 2
  mkdir -p "$folder"
  start_helper "$s"
  for kind in "$@"; do helper "$s" export "$kind" </dev/null > "$folder/$kind"; done
  stop_helper "$s"
}

same_personal() { # same_personal BEFORE AFTER KINDS…: do two folders of exports hold the same?
  local before="$1" after="$2" kind
  shift 2
  for kind in "$@"; do data compare "$kind" "$before/$kind" "$after/$kind" || return 1; done
}

# phonehop has to take away its file and its permission itself.
nothing_left() {
  local left now
  left="$(on "$1" "ls /data/local/tmp/phonehop 2>/dev/null || true")"
  [ -z "$left" ] || fail "phonehop left its helper on $1: $left"
  now="$(mode "$1" WRITE_SMS)"
  [ "$now" = ignore ] || fail "WRITE_SMS of adb's shell of $1 is '$now' afterwards, not 'ignore'"
}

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

# How many of a kind `seed_personal` makes, with COUNT and PICTURES of the script. The cancelled
# dates of the weekly event are not events of their own, but its moved date is.
made() { if [ "$1" = messages ]; then echo $((COUNT + PICTURES)); else echo "$COUNT"; fi; }
