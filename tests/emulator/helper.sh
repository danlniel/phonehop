#!/usr/bin/env bash
# phonehop's helper alone, against the real providers of an emulator (no phonehop needed).
# Usage: helper.sh emulator-5554
# It DELETES the contacts, calls, messages and events of that emulator.
set -euo pipefail
S="$1"
case "$S" in emulator-*) ;; *) echo "only for an emulator: this deletes personal data" >&2; exit 64 ;; esac
ADB="${ADB:-adb}"
HERE="$(cd "$(dirname "$0")" && pwd)"
DEX=/data/local/tmp/phonehop/helper.dex
OUT="$(mktemp -d)"
fail() { echo "FAIL: $*" >&2; exit 1; }
sh_phone() { "$ADB" -s "$S" shell "$1" </dev/null | tr -d '\r'; }
# The same line as in phonehop (category/phone_data/helper.rs).
# shellcheck disable=SC2016  # for the phone's shell
START='export CLASSPATH="$1"; shift; exec app_process /system/bin org.phonehop.helper.Main "$@"'
helper() { "$ADB" -s "$S" shell -T "sh -c '$START' sh $DEX $*"; }
data() { python3 "$HERE/personal_data.py" "$@"; }
op() { sh_phone "appops set com.android.shell $1 $2"; }
# The mode as `appops get` gives it: "WRITE_SMS: allow; time=…", or "No operations." and
# "Default mode: ignore" when nobody set it. `appops set … default` is not the way back: it lets
# the shell write, because it holds the permission WRITE_SMS (Android 12+).
mode() {
  sh_phone "appops get com.android.shell $1" |
    sed -n "s/^$1: \([a-z]*\).*/\1/p; s/^Default mode: \([a-z]*\).*/\1/p" | head -1
}
SMS_MODE=
cleanup() {
  if [ -n "$SMS_MODE" ]; then op WRITE_SMS "$SMS_MODE" || true; fi
  sh_phone "rm -rf /data/local/tmp/phonehop" || true
  rm -rf "$OUT"
}
trap cleanup EXIT

wipe() {
  sh_phone "content delete --uri 'content://com.android.contacts/raw_contacts?caller_is_syncadapter=true' --where '_id>0'"
  sh_phone "content delete --uri content://com.android.calendar/events --where '_id>0'"
  if [ "$SDK" -ge 31 ]; then sh_phone "content delete --uri content://call_log/calls --where '_id>0'"; fi
  if [ "$SDK" -ge 29 ]; then
    op WRITE_SMS allow
    sh_phone "content delete --uri content://sms --where '_id>0'"
    sh_phone "content delete --uri content://mms --where '_id>0'"
    op WRITE_SMS "$SMS_MODE"
  fi
}

# The script before may have just restarted adbd (`adb unroot`). Not wait-for-device: it has no
# time limit. The helper runs as adb's shell, uid 2000.
for i in $(seq 0 60); do
  [ "$(sh_phone "id -u" 2>/dev/null)" = 2000 ] && break
  [ "$i" = 60 ] && fail "no adb shell with uid 2000 within 60 s"
  sleep 1
done
SDK="$(sh_phone "getprop ro.build.version.sdk")"
sh_phone "mkdir -p /data/local/tmp/phonehop"
"$ADB" -s "$S" push "$HERE/../../helper/helper.dex" "$DEX" >/dev/null
KINDS="contacts calendar"
if [ "$SDK" -ge 29 ]; then KINDS="$KINDS messages"; fi
if [ "$SDK" -ge 31 ]; then KINDS="$KINDS calls"; fi
echo "== what adb's shell may do on API $SDK: $KINDS"
for name in WRITE_SMS READ_RESTRICTED_MESSAGES; do
  echo "   appops get $name: $(sh_phone "appops get com.android.shell $name 2>&1" | paste -s -d '|' -)"
done
if [ "$SDK" -ge 29 ]; then
  SMS_MODE="$(mode WRITE_SMS)"
  SMS_MODE="${SMS_MODE:-ignore}"
fi
wipe
time helper export contacts > "$OUT/empty" || fail "the helper does not start"
grep -q '"end"' <<<"$(tail -1 "$OUT/empty")" || fail "no last line: $(cat "$OUT/empty")"

if [ "$SDK" -ge 29 ]; then
  echo "== without the app op Android takes nothing, and the helper says so"
  op WRITE_SMS ignore
  ANSWER="$(data seed messages 3 1 | helper import messages)"
  op WRITE_SMS "$SMS_MODE"
  echo "   $ANSWER"
  grep -q '"written":0' <<<"$ANSWER" || fail "written without permission: $ANSWER"
fi

for kind in $KINDS; do
  case "$kind" in messages | calls) ;; *) continue ;; esac
  echo "== $kind: the phone says which SIMs it has, with their numbers"
  helper export "$kind" no-files > "$OUT/sims"
  # An emulator has one. Its number is made up, and so is the rest of what is printed here.
  grep '^{"sim":' "$OUT/sims" || fail "$kind: not a word about SIMs"
  grep -q '^{"sim":{"_id":[0-9]*,"icc_id":"89[0-9]*"' "$OUT/sims" || fail "$kind: no SIM with its number"
done

for kind in $KINDS; do
  echo "== $kind: written, read back, and nothing changed in what phonehop compares"
  if [ "$kind" = messages ]; then op WRITE_SMS allow; fi
  data seed "$kind" 40 10 | helper import "$kind" > "$OUT/answer"
  grep -q '"failed":0' "$OUT/answer" || fail "$kind: $(cat "$OUT/answer")"
  helper export "$kind" > "$OUT/$kind.1"
  data check "$kind" "$OUT/$kind.1" 40 10
done
if [ "$SDK" -ge 29 ]; then
  echo "== Android shows adb's shell only messages that were received or sent"
  # 5: could not be sent. It is written, and neither counted nor read back.
  echo '{"sms":{"address":"+15550000001","date":1770000000000,"type":5,"read":1,"seen":1,"body":"not sent"}}' |
    helper import messages > "$OUT/answer"
  grep -q '"written":0,"failed":0' "$OUT/answer" || fail "an unsent message: $(cat "$OUT/answer")"
  # Only those with messages: the messaging app may keep empty ones of its own.
  THREADS="$(sh_phone "content query --uri 'content://mms-sms/conversations?simple=true' --projection _id --where 'message_count>0'" | grep -c '^Row' || true)"
  [ "$THREADS" = 41 ] || fail "$THREADS conversations instead of 40 people and 1 group"
  op WRITE_SMS "$SMS_MODE"
  [ "$(mode WRITE_SMS)" = "$SMS_MODE" ] || fail "WRITE_SMS is $(mode WRITE_SMS), not $SMS_MODE again"
fi
MONDAYS="$(sh_phone "content query --uri content://com.android.calendar/instances/when/1773000000000/1777000000000 --projection begin:title --sort begin" | grep Weekly | sed 's/.*begin=\([0-9]*\).*/\1/' | paste -s -d ' ' -)"
# 16 March 9:00 (UTC+1), 30 March 14:00 and 6 April 9:00 (UTC+2); 23 March and 13 April are
# cancelled.
[ "$MONDAYS" = "1773648000000 1774872000000 1775458800000" ] || fail "the repeated event is on: $MONDAYS"
END="$(sh_phone "content query --uri content://com.android.calendar/events --projection dtend --where \"title='No end'\"")"
[ "$END" = "Row: 0 dtend=1780306200000" ] || fail "an event of 90 minutes ends: $END"
echo "HELPER E2E OK (API $SDK)"
