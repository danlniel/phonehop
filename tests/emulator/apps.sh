#!/usr/bin/env bash
# Apps end-to-end: a non-root, then a root round trip of the test app.
# Usage: apps.sh <serial> <phonehop>   (ANDROID_HOME must point at an SDK with build-tools;
# a JDK must be on PATH)
set -euo pipefail
S="$1"
PH="$2"
ADB="${ADB:-adb}"
PKG=org.phonehop.e2e
HERE="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=tests/emulator/personal_lib.sh
. "$HERE/personal_lib.sh"
wait_for_emulator "$S"
OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT

sh_phone() { "$ADB" -s "$S" shell "$1" | tr -d '\r'; }
# Android removes an app's folders when it uninstalls the app, and `rm` fails when a folder goes
# away under it: "No such file or directory" on an Android 13 emulator (2026-12-24).
remove() { # remove FOLDER…
  local i
  for i in 1 2 3 4 5; do
    if sh_phone "rm -rf $*"; then return 0; fi
    sleep 1
  done
  echo "What is there:"
  sh_phone "ls -laR $*" || true
  fail "could not remove $* from the phone in 5 tries"
}
latest() { ls -d "$1"/phonehop_* | tail -1; }
# Says what is not checked because phonehop does it wrong today. On GitHub also as a warning on
# the run. Remove the call, and what it skips, together with the bug.
known_bug() {
  echo "KNOWN BUG, NOT CHECKED: $*"
  [ -z "${GITHUB_ACTIONS:-}" ] || echo "::warning title=Known bug (not checked)::$*"
}
SDK=$(sh_phone "getprop ro.build.version.sdk")
WIFI_STORE=/data/misc/apexdata/com.android.wifi/WifiConfigStore.xml   # Android 11+

"$HERE/build-test-apk.sh" "$OUT/apk" 1 "$OUT/e2e.jks" >/dev/null
INSTALLER=$(sh_phone "pm list packages" | sed -n 's/^package:\(.*packageinstaller\)$/\1/p' | head -1)
[ -n "$INSTALLER" ] || fail "no package installer app on this image"

install_test_app() {
  "$ADB" -s "$S" push "$OUT/apk/base.apk" "$OUT/apk/split_config.de.apk" /data/local/tmp/ >/dev/null
  local sid
  sid=$(sh_phone "pm install-create -r -i $INSTALLER" | sed -n 's/.*\[\([0-9]*\)\].*/\1/p')
  sh_phone "pm install-write $sid base.apk /data/local/tmp/base.apk" >/dev/null
  sh_phone "pm install-write $sid split_config.de.apk /data/local/tmp/split_config.de.apk" >/dev/null
  sh_phone "pm install-commit $sid" | grep -q Success || fail "installing the test app"
  sh_phone "rm -f /data/local/tmp/base.apk /data/local/tmp/split_config.de.apk"
}

# The lines of `dumpsys package` that the checks look at, to show what the phone said.
dump_lines() {
  grep -E "Package \[|versionCode=|installerPackageName=|CAMERA|User 0:|runtime permissions:|Exception" <<<"$1" | head -20
}

check_app() {
  [ "$(sh_phone "pm path $PKG" | grep -c '^package:')" = 2 ] || fail "base and split are not both installed"
  local d
  d=$(sh_phone "dumpsys package $PKG")
  grep -q "versionCode=1 " <<<"$d" || fail "wrong version; dumpsys said:
$(dump_lines "$d")"
  grep -q "installerPackageName=$INSTALLER" <<<"$d" || fail "installer not kept; dumpsys said:
$(dump_lines "$d")"
  grep -q "android.permission.CAMERA: granted=true" <<<"$d" || fail "CAMERA not granted again; dumpsys said:
$(dump_lines "$d")"
}

# The root round trip needs CAMERA granted when it backs up; $1 says after which step.
still_granted() {
  local d
  d=$(sh_phone "dumpsys package $PKG")
  grep -q "android.permission.CAMERA: granted=true" <<<"$d" || fail "CAMERA is no longer granted after $1; dumpsys said:
$(dump_lines "$d")"
}

# Starts the test app's Probe activity and prints its report (see Probe.java). The nonce
# tells this run's report from an older probe.txt (app data restores bring one back).
probe() {
  local nonce="n$RANDOM$RANDOM" i out=""
  for i in $(seq 0 44); do
    if [ $((i % 15)) = 0 ]; then
      # No -W: it waits for the launch to finish, and an activity that ends in onCreate
      # without drawing may never report that (the report file is what this waits for).
      sh_phone "am start -n $PKG/.Probe --es nonce $nonce${1:+ --es mode $1}" >/dev/null || true
    fi
    out=$(sh_phone "run-as $PKG cat files/probe.txt 2>/dev/null" || true)
    if grep -qx "nonce=$nonce" <<<"$out"; then
      printf '%s\n' "$out"
      return 0
    fi
    sleep 1
  done
  fail "the test app did not report within 45 s (last report: $out)"
}

field() { sed -n "s/^$1=//p" <<<"$2"; }

# Each data place holds the file the app wrote there, readable, and the app can add files.
check_places() { # check_places REPORT PLACE…
  local p report="$1"
  shift
  for p in "$@"; do
    [ "$(field "$p" "$report")" = "$p|ok" ] || fail "the app cannot use its $p data: $(field "$p" "$report")"
  done
}

# A restored file has its folder's owner and SELinux label
# (run-as cannot tell: it reads files even without the app's MCS categories).
same_owner_and_label() {
  local dir="$1" file="$2" uid a b
  uid=$(sh_phone "stat -c %u $dir")
  b=$(sh_phone "stat -c %u $file")
  [ -n "$uid" ] && [ "$uid" = "$b" ] || fail "$file belongs to uid '$b', its folder $dir to '$uid'"
  a=$(sh_phone "ls -dZ $dir" | awk '{print $1}')
  b=$(sh_phone "ls -dZ $file" | awk '{print $1}')
  [ -n "$a" ] && [ "$a" = "$b" ] || fail "$file has label '$b', its folder $dir has '$a'"
  echo "  $file: uid $uid, label $b"
}

SSAID_FILE=/data/system/users/0/settings_ssaid.xml

# Waits until the framework answers again after `start` (sys.boot_completed stays 1 across
# stop/start). The package manager answers a moment before the settings provider is
# installed, and until then `dumpsys package` prints only an exception: wait for both.
wait_for_framework() {
  local i
  for i in $(seq 0 180); do
    sh_phone "pm path android >/dev/null 2>&1 && settings get global device_provisioned >/dev/null 2>&1 && echo up" | grep -q up && return 0
    sleep 1
  done
  fail "the framework did not come back within 180 s"
}

# Gives the test app the device ID $1, as if it came from another phone: Android derives an
# app's ID from a per-phone key and the app's signer, so on one emulator a reinstall gets the
# same ID back by itself and only a different value shows that the restore wrote it.
# Same steps as phonehop's own restore, done here with the phone's tools (root).
set_device_id() {
  local out
  # `stop` loses what the package manager has not written yet (a grant made a few seconds
  # earlier was gone on API 31): let it settle first, as phonehop's restore does.
  sleep 15
  out=$("$ADB" -s "$S" shell -T "sh -s" <<EOF | tr -d '\r'
f=$SSAID_FILE
t=/data/local/tmp/phonehop-e2e-ssaid.xml
abx=\$(head -c 3 \$f)
stop
if { if [ "\$abx" = ABX ]; then abx2xml \$f \$t; else cp \$f \$t; fi; } &&
  sed -i '/package="$PKG"/s/alue="[0-9a-f]*"/alue="$1"/g' \$t &&
  grep -q 'value="$1"' \$t &&
  { if [ "\$abx" = ABX ]; then xml2abx -i \$t; fi; } &&
  chown system:system \$t && chmod 600 \$t && mv \$t \$f && restorecon \$f 2>/dev/null
then echo "@ok"; else echo "@fail"; rm -f \$t; fi
start
EOF
)
  wait_for_framework
  grep -qx "@ok" <<<"$out" || fail "could not set the test app's device ID: $out"
}

forget_wifi() {
  local id
  id=$(sh_phone "cmd wifi list-networks" | awk '/phonehop-e2e/ && id == "" {id = $1} END {print id}')  # its upgrade twin (^) has the same id
  [ -z "$id" ] || sh_phone "cmd wifi forget-network $id" >/dev/null
}

# Non-root: APKs with their installer, permissions, and app media.
"$ADB" -s "$S" unroot >/dev/null 2>&1 || true
"$ADB" -s "$S" wait-for-device
sh_phone "pm uninstall $PKG" >/dev/null || true
install_test_app
sh_phone "pm grant $PKG android.permission.CAMERA"
check_places "$(probe write)" media photo
# phonehop can also work when Android does not say whether it is unlocked, but only after a long
# wait. So a new Android that says it in other words must not go unnoticed.
"$PH" check -d "$S" --apps > "$OUT/check.txt" 2>&1 || { cat "$OUT/check.txt"; fail "phonehop check"; }
! grep -q "lock state" "$OUT/check.txt" || { cat "$OUT/check.txt"; fail "phonehop cannot read the lock state of this Android"; }
grep -q "^  App media .* ready " "$OUT/check.txt" || { cat "$OUT/check.txt"; fail "phonehop check does not offer app media"; }

"$PH" backup -d "$S" --only apps,permissions,appmedia --apps "$PKG" --no-encrypt --to "$OUT/plain"
B="$(latest "$OUT/plain")"
"$PH" verify "$B"
"$PH" inspect "$B" > "$OUT/inspect.txt"
grep -q "$PKG" "$OUT/inspect.txt" || { cat "$OUT/inspect.txt"; fail "inspect does not list the app"; }
grep -q "appmedia  *$PKG" "$OUT/inspect.txt" || { cat "$OUT/inspect.txt"; fail "inspect does not list the app's media"; }
MEDIA=/storage/emulated/0/Android/media/$PKG
media_files() { sh_phone "cd $MEDIA && find . -type f -exec stat -c '%s %Y %n' {} + | sort; cat media.txt photo.jpg"; }
MEDIA_BEFORE=$(media_files)
grep -q photo.jpg <<<"$MEDIA_BEFORE" || fail "the app's media is not in $MEDIA: $MEDIA_BEFORE"
# As on a new phone: no app, and no folder of it (uninstalling removes it; make sure).
no_app() {
  sh_phone "pm uninstall $PKG" >/dev/null
  remove "$MEDIA"
}
# The shell wrote these files, and the app must be able to use them as its own.
media_is_back() { # media_is_back WHEN
  [ "$(media_files)" = "$MEDIA_BEFORE" ] || fail "$1: app media differs. Before: $MEDIA_BEFORE. Now: $(media_files)"
  check_places "$(probe)" media photo
  echo "  $1: the app reads its restored media and can add to it"
}
no_app
"$PH" restore -d "$S" --yes "$B"
check_app
media_is_back "app and media in one restore"
# The other way round: the media waits for its app.
no_app
"$PH" restore -d "$S" --yes --only appmedia "$B" > "$OUT/media.txt" 2>&1 || { cat "$OUT/media.txt"; fail "restoring app media alone"; }
grep -q "the app is not on this phone" "$OUT/media.txt" || { cat "$OUT/media.txt"; fail "nothing says that the app is missing"; }
"$PH" restore -d "$S" --yes --only apps,permissions "$B"
check_app
media_is_back "media first, then the app"
"$PH" restore -d "$S" --yes "$B" > "$OUT/again.txt" 2>&1
grep -q "already has version" "$OUT/again.txt" || { cat "$OUT/again.txt"; fail "a second restore did not skip the installed app"; }
echo "apps non-root OK"

# Root: app data in all four places, app media, device ID, Wi-Fi (Android 11+). Secrets need a
# password.
echo "root round trip: restarting adbd as root"
"$ADB" -s "$S" root >/dev/null
for i in $(seq 0 60); do   # not wait-for-device: it has no time limit
  [ "$(sh_phone "id -u" 2>/dev/null)" = 0 ] && break
  [ "$i" = 60 ] && fail "adbd did not come back as root within 60 s"
  sleep 1
done
echo "root round trip: starting the test app"
CE=/data/data/$PKG
DE=/data/user_de/0/$PKG
EXT=/data/media/0/Android/data/$PKG
if [ "$SDK" -le 28 ]; then OBB=/data/media/obb/$PKG; else OBB=/data/media/0/Android/obb/$PKG; fi
BEFORE=$(probe write)
check_places "$BEFORE" ce de ext obb media photo
sh_phone "ls $OBB/obb.txt" | grep -q "^$OBB/obb.txt$" || fail "obb files are not in $OBB on this Android"
# Long names: tar on Android 9 and 10 does not take them all, so phonehop writes some itself.
# There tar also stops at a link to a name of 100 bytes or more, so phonehop reads those itself.
LONG="$(printf 'n%.0s' $(seq 1 120))"
long_names() { sh_phone "cd $CE/files/long && find . | sort && cat $LONG.txt $LONG/$LONG.txt ${LONG:0:60}/${LONG:0:70}/deep.txt && readlink $LONG.link && readlink link"; }
sh_phone "mkdir -p $CE/files/long && cd $CE/files/long && mkdir -p $LONG ${LONG:0:60}/${LONG:0:70} && echo one > $LONG.txt && echo two > $LONG/$LONG.txt && echo deep > ${LONG:0:60}/${LONG:0:70}/deep.txt && ln -s ${LONG:0:60} $LONG.link && ln -s $LONG.txt link"
NAMES=$(long_names)
[ "$(grep -c . <<<"$NAMES")" = 14 ] || fail "could not make files with long names: $NAMES"
OWN_ID=$(field android_id "$BEFORE")
[ -n "$OWN_ID" ] && [ "$OWN_ID" != null ] || fail "the test app has no ANDROID_ID: $BEFORE"
# The settings provider writes the new device ID to its file a little later.
for i in $(seq 0 30); do
  sh_phone "grep -q $PKG $SSAID_FILE && echo saved" | grep -q saved && break
  [ "$i" = 30 ] && fail "the device ID of $PKG was not saved within 30 s"
  sleep 1
done
OLD_ID=0123456789abcdef
[ "$OWN_ID" != "$OLD_ID" ] || OLD_ID=fedcba9876543210
still_granted "adb root and starting the app"
echo "root round trip: giving the app a device ID of its own"
set_device_id "$OLD_ID"
still_granted "restarting the framework"
[ "$(field android_id "$(probe)")" = "$OLD_ID" ] || fail "the test app does not see the device ID written into $SSAID_FILE"
ONLY=apps,permissions,appdata,deviceid,appmedia
if [ "$SDK" -ge 30 ]; then
  sh_phone "cmd wifi add-network phonehop-e2e wpa2 e2epass123" >/dev/null
  # The fake phone answers with the same words (fake_phone/system.rs).
  if [ "$SDK" = 30 ]; then WORDS='wpa2'; else WORDS='wpa2-psk'; fi
  sh_phone "cmd wifi list-networks" | grep -qE "phonehop-e2e +$WORDS *$" ||
    fail "Android lists networks in other words: $(sh_phone "cmd wifi list-networks")"
fi
if [ "$SDK" -ge 30 ]; then
  # Android writes its Wi-Fi store 10–15 s after a change (tried 2026-12-21).
  for i in $(seq 0 60); do
    sh_phone "grep -q phonehop-e2e $WIFI_STORE && echo saved" | grep -q saved && break
    [ "$i" = 60 ] && fail "the Wi-Fi network was not saved within 60 s"
    sleep 1
  done
  ONLY="$ONLY,wifi"
fi
export PHONEHOP_PASSWORD="e2e secret"
"$PH" backup -d "$S" --only "$ONLY" --apps "$PKG" --to "$OUT/root"
B="$(latest "$OUT/root")"
"$PH" verify "$B"
sh_phone "pm uninstall $PKG" >/dev/null
# A new phone has none of the app's folders (uninstall removes them; make sure).
remove "$CE" "$DE" "$EXT" "$OBB" "$MEDIA"
if [ "$SDK" -ge 30 ]; then forget_wifi; fi
# Device IDs only when asked for. The output is kept: a Wi-Fi network that phonehop waited for
# in vain is named there.
if ! "$PH" restore -d "$S" --yes --only "$ONLY" "$B" > "$OUT/root-restore.txt" 2>&1; then
  cat "$OUT/root-restore.txt"
  fail "the root restore failed"
fi
cat "$OUT/root-restore.txt"
if grep -q "had not saved it" "$OUT/root-restore.txt"; then
  fail "phonehop waited a minute for Android to save the Wi-Fi network, in vain"
fi
unset PHONEHOP_PASSWORD
check_app
same_owner_and_label "$CE" "$CE/files/ce.txt"
same_owner_and_label "$DE" "$DE/files/de.txt"
same_owner_and_label "$CE" "$CE/files/long/$LONG/$LONG.txt"
[ "$(long_names)" = "$NAMES" ] || fail "files with long names differ. Before: $NAMES. Now: $(long_names)"
same_owner_and_label "$EXT" "$EXT/files/ext.txt"
same_owner_and_label "$OBB" "$OBB/obb.txt"
AFTER=$(probe)
check_places "$AFTER" ce de ext obb media photo
[ "$(field android_id "$AFTER")" = "$OLD_ID" ] || fail "the app sees device ID $(field android_id "$AFTER") after the restore, not the backup's"
echo "  the app reads its restored files and sees its old device ID"
if [ "$SDK" -ge 30 ]; then
  # Android saves a new network some seconds later. Restoring the device ID stops Android's
  # framework, and a network that is not saved by then would be lost: phonehop waits for it.
  LIST=$(sh_phone "cmd wifi list-networks")
  if ! grep -q phonehop-e2e <<<"$LIST"; then
    SAVED=$(sh_phone "grep -q phonehop-e2e $WIFI_STORE && echo yes || echo no")
    fail "Wi-Fi network not added back. Saved by Android: $SAVED. Android's list: $LIST"
  fi
  forget_wifi
fi
sh_phone "pm uninstall $PKG" >/dev/null
"$ADB" -s "$S" unroot >/dev/null 2>&1 || true
echo "APPS E2E OK"
