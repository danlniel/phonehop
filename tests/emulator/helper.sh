#!/usr/bin/env bash
# phonehop's helper alone, against the real providers of an emulator (no phonehop needed).
# Usage: helper.sh emulator-5554
# It DELETES the contacts, calls, messages and events of that emulator.
set -euo pipefail
S="$1"
ADB="${ADB:-adb}"
# shellcheck source=tests/emulator/personal_lib.sh
. "$(dirname "$0")/personal_lib.sh"
only_emulator "$S"
OUT="$(mktemp -d)"
trap 'stop_helper "$S"; rm -rf "$OUT"' EXIT

wait_for_shell "$S"
SDK="$(sdk "$S")"
KINDS="$(kinds "$S")"
echo "== what adb's shell may do on API $SDK: $(paste -s -d ' ' - <<<"$KINDS")"
for name in WRITE_SMS READ_RESTRICTED_MESSAGES; do
  echo "   appops get $name: $(on "$S" "appops get com.android.shell $name 2>&1" | paste -s -d '|' -)"
done
[ "$(mode "$S" WRITE_SMS)" = ignore ] || fail "WRITE_SMS is '$(mode "$S" WRITE_SMS)' before anybody set it"
wipe_personal "$S"
start_helper "$S"
time helper "$S" export contacts > "$OUT/empty" || fail "the helper does not start"
grep -q '"end"' <<<"$(tail -1 "$OUT/empty")" || fail "no last line: $(cat "$OUT/empty")"

if [ "$SDK" -ge 29 ]; then
  echo "== without the app op Android takes nothing, and the helper says so"
  ANSWER="$(data seed messages 3 1 | helper "$S" import messages)"
  echo "   $ANSWER"
  grep -q '"written":0' <<<"$ANSWER" || fail "written without permission: $ANSWER"
fi

for kind in $KINDS; do
  case "$kind" in messages | calls) ;; *) continue ;; esac
  echo "== $kind: the phone says which SIMs it has, with their numbers"
  helper "$S" export "$kind" no-files > "$OUT/sims"
  # An emulator has one. Its number is made up, and so is the rest of what is printed here.
  grep '^{"sim":' "$OUT/sims" || fail "$kind: not a word about SIMs"
  grep -q '^{"sim":{"_id":[0-9]*,"icc_id":"89[0-9]*"' "$OUT/sims" || fail "$kind: no SIM with its number"
done

for kind in $KINDS; do
  echo "== $kind: written, read back, and nothing changed in what phonehop compares"
  if [ "$kind" = messages ]; then op "$S" WRITE_SMS allow; fi
  data seed "$kind" 40 10 | helper "$S" import "$kind" > "$OUT/answer"
  grep -q '"failed":0' "$OUT/answer" || fail "$kind: $(cat "$OUT/answer")"
  helper "$S" export "$kind" > "$OUT/$kind.1"
  data check "$kind" "$OUT/$kind.1" 40 10
done
if [ "$SDK" -ge 29 ]; then
  echo "== Android shows adb's shell only messages that were received or sent"
  # 5: could not be sent. It is written, and neither counted nor read back.
  echo '{"sms":{"address":"+15550000001","date":1770000000000,"type":5,"read":1,"seen":1,"body":"not sent"}}' |
    helper "$S" import messages > "$OUT/answer"
  grep -q '"written":0,"failed":0' "$OUT/answer" || fail "an unsent message: $(cat "$OUT/answer")"
  # Only those with messages: the messaging app may keep empty ones of its own.
  THREADS="$(on "$S" "content query --uri 'content://mms-sms/conversations?simple=true' --projection _id --where 'message_count>0'" | grep -c '^Row' || true)"
  [ "$THREADS" = 41 ] || fail "$THREADS conversations instead of 40 people and 1 group"
  echo "== many long texts: Android takes about 1 MB in one call, and says nothing when it was more"
  data seed long_texts 500 | helper "$S" import messages > "$OUT/answer"
  grep -q '"written":500,"failed":0' "$OUT/answer" || fail "500 long texts: $(cat "$OUT/answer")"
  op "$S" WRITE_SMS ignore
  [ "$(mode "$S" WRITE_SMS)" = ignore ] || fail "WRITE_SMS is $(mode "$S" WRITE_SMS), not ignore again"
fi
echo "== a reason never quotes what somebody wrote"
{
  echo '{"account":"phone"}'
  echo '{"starred":0,"groups":[],"data":"private words"}'
} | helper "$S" import contacts > "$OUT/answer"
{
  echo '{"calendar":{"calendar_displayName":"phonehop e2e"}}'
  echo '{"event":{"uid":"x","start":{"text":"private words T"},"columns":{"title":"x"},"reminders":[]}}'
  echo '{"event":{"uid":"y","start":{"text":"20260601T080000Z"},"columns":{"rrule":"private words"},"reminders":[],"seconds":60}}'
} | helper "$S" import calendar >> "$OUT/answer"
sed 's/^/   /' "$OUT/answer"
[ "$(grep -c '"failed":[1-9]' "$OUT/answer")" = 2 ] || fail "a broken contact and event were taken"
if grep -q private "$OUT/answer"; then fail "a reason quotes a row"; fi
MONDAYS="$(on "$S" "content query --uri content://com.android.calendar/instances/when/1773000000000/1777000000000 --projection begin:title --sort begin" | grep Weekly | sed 's/.*begin=\([0-9]*\).*/\1/' | paste -s -d ' ' -)"
# 16 March 9:00 (UTC+1), 30 March 14:00 and 6 April 9:00 (UTC+2); 23 March and 13 April are
# cancelled.
[ "$MONDAYS" = "1773648000000 1774872000000 1775458800000" ] || fail "the repeated event is on: $MONDAYS"
END="$(on "$S" "content query --uri content://com.android.calendar/events --projection dtend --where \"title='No end' AND deleted=0\"")"
[ "$END" = "Row: 0 dtend=1780306200000" ] || fail "an event of 90 minutes ends: $END"
echo "HELPER E2E OK (API $SDK)"
