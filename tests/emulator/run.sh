#!/usr/bin/env bash
# End-to-end: seed → backup → verify → wipe → restore → compare. Usage: run.sh <serial> <phonehop>
set -euo pipefail
S="$1"
PH="$2"
ADB="${ADB:-adb}"
# shellcheck source=tests/emulator/personal_lib.sh
. "$(dirname "$0")/personal_lib.sh"
wait_for_emulator "$S"
R=/storage/emulated/0
SDK="$("$ADB" -s "$S" shell getprop ro.build.version.sdk | tr -d '\r')"
OUT="$(mktemp -d)"
# A real 8x8 JPEG (369 bytes): Android 9's scanner keeps undecodable "images"
# out of MediaStore's image list (media_type 0), so a placeholder would fail.
PHOTO_B64='/9j/4AAQSkZJRgABAQAASABIAAD/wAALCAAIAAgBAREA/8QAHwAAAQUBAQEBAQEAAAAAAAAAAAECAwQFBgcICQoL/8QAtRAAAgEDAwIEAwUFBAQAAAF9AQIDAAQRBRIhMUEGE1FhByJxFDKBkaEII0KxwRVS0fAkM2JyggkKFhcYGRolJicoKSo0NTY3ODk6Q0RFRkdISUpTVFVWV1hZWmNkZWZnaGlqc3R1dnd4eXqDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ2uHi4+Tl5ufo6erx8vP09fb3+Pn6/9sAQwAGBgYGBgYKBgYKDgoKCg4SDg4ODhIXEhISEhIXHBcXFxcXFxwcHBwcHBwcIiIiIiIiJycnJycsLCwsLCwsLCws/90ABAAB/9oACAEBAAA/AKmmL/whfg+TVYRi7l229pxn9/IDhuVZfkUM+GGDt255r//Z'
trap 'rm -rf "$OUT"' EXIT

sh_phone() { "$ADB" -s "$S" shell "$1"; }

# A freshly created emulator reports sys.boot_completed a few seconds before
# shared storage accepts writes (mkdir there says "Permission denied").
wait_for_storage() {
  local i
  for i in $(seq 0 60); do
    if sh_phone "mkdir -p '$R/DCIM' && touch '$R/DCIM/.phonehop-probe' && rm '$R/DCIM/.phonehop-probe'" >/dev/null 2>&1; then
      echo "shared storage writable after $((i * 2)) s"
      return 0
    fi
    sleep 2
  done
  echo "FAIL: shared storage not writable after 120 s"
  sh_phone "ls -la '$R'" || true
  exit 1
}

# Android 9 rescans restored files in the background after the broadcast, so
# MediaStore can lag behind the restore; Android 10+ scans before restore ends.
wait_for_media() {
  local name="$1" i out
  for i in $(seq 0 30); do
    out="$(sh_phone "content query --uri content://media/external/images/media --projection _display_name")"
    if grep -qF "$name" <<<"$out"; then
      echo "MediaStore lists '$name' after $((i * 2)) s"
      return 0
    fi
    sleep 2
  done
  echo "FAIL: MediaStore does not list '$name' after 60 s. It lists:"
  echo "$out"
  echo "--- its row in the files table (media_type 1 = image, 0 = not media; no row = never scanned):"
  sh_phone "content query --uri content://media/external/file --projection _data:media_type:mime_type --where \"_data LIKE '%/$name'\"" || true
  echo "--- media scanner log:"
  sh_phone "logcat -d -s MediaScannerReceiver:V MediaScannerService:V MediaScanner:V MediaProvider:V" | tail -20 || true
  exit 1
}

# 120 letters: tar puts a name over 100 bytes into a record of its own, or a path into two
# halves of its header, and Android 9 and 10 do not read such a record safely.
LONG="$(printf 'n%.0s' $(seq 1 120))"

# Android can write a thumbnail into a folder while `rm` removes it: "Directory not empty" on an
# Android 11 emulator that had just started (2026-12-24).
wipe() {
  local i
  for i in 1 2 3 4 5; do
    if sh_phone "rm -rf '$R/DCIM/Camera' '$R/Download/ph e2e' '$R/Pictures/.thumbnails'"; then
      return 0
    fi
    sleep 1
  done
  echo "FAIL: could not remove the test files from the phone in 5 tries. What is there:"
  sh_phone "ls -laR '$R/DCIM/Camera' '$R/Download/ph e2e' '$R/Pictures/.thumbnails'" || true
  exit 1
}

seed() {
  wipe
  sh_phone "mkdir -p '$R/DCIM/Camera' '$R/Download/ph e2e' '$R/Pictures/.thumbnails'"
  printf '%s' "$PHOTO_B64" | base64 --decode > "$OUT/a.jpg"
  head -c 3000000 /dev/urandom > "$OUT/big.bin"
  "$ADB" -s "$S" push "$OUT/a.jpg" "$R/DCIM/Camera/e2e photo.jpg" >/dev/null
  "$ADB" -s "$S" push "$OUT/big.bin" "$R/Download/ph e2e/big file.bin" >/dev/null
  "$ADB" -s "$S" push "$OUT/a.jpg" "$R/Pictures/.thumbnails/t.jpg" >/dev/null
  sh_phone "touch -d 2020-01-02T03:04:05 '$R/DCIM/Camera/e2e photo.jpg' '$R/Download/ph e2e/big file.bin'"
  sh_phone "cd '$R/Download/ph e2e' && mkdir -p '${LONG:0:60}/${LONG:0:70}' && echo deep > '${LONG:0:60}/${LONG:0:70}/deep.txt' && echo long > '$LONG.txt'"
}

# Size, date and name of each file, then what is in it.
listing() {
  local files="'$R/DCIM/Camera' '$R/Download/ph e2e' -type f"
  sh_phone "find $files -exec stat -c '%s %Y %n' {} + | sort; find $files -exec sha256sum {} + | sort"
}

# What is really there, when a restore went wrong. A restored file once had the right date and
# 0 bytes, and nobody could tell whether the file was empty or its listing old. Apps and adb
# see /storage/emulated/0; the files are stored in /data/media/0.
show_files() {
  local seconds look='ls -lR DCIM/Camera "Download/ph e2e"
    find DCIM/Camera "Download/ph e2e" -type f | while read -r f; do echo "$(cat "$f" | wc -c) bytes in $f"; done'
  for seconds in 0 5; do
    sleep "$seconds"
    echo "--- $R, $seconds s later:"
    printf 'cd %s\n%s\n' "$R" "$look" | "$ADB" -s "$S" shell sh || true
    echo "--- /data/media/0:"
    printf 'cd /data/media/0\n%s\n' "$look" | "$ADB" -s "$S" shell su 0 sh || true
  done
}

restore() { # restore BACKUP
  "$PH" restore -d "$S" --yes "$1" || { echo "FAIL: restore (exit $?)"; show_files; exit 1; }
}

# The phone must have the files it had before.
same_files() { # same_files NAME
  listing > "$OUT/$1.txt"
  diff "$OUT/before.txt" "$OUT/$1.txt" || { echo "FAIL: the files differ"; show_files; exit 1; }
}

# Restoring again must keep what the phone has: identical files are skipped, and a file
# of its own is kept, also when its name differs from the backup's only in case.
restore_again() {
  local B="$1" got
  restore "$B"
  same_files again
  sh_phone "rm '$R/Download/ph e2e/big file.bin' && echo mine > '$R/Download/ph e2e/BIG FILE.BIN'"
  restore "$B"
  got="$(sh_phone "cat '$R/Download/ph e2e/BIG FILE.BIN'" | tr -d '\r')"
  if [ "$got" != "mine" ] || sh_phone "ls '$R/Download/ph e2e'" | tr -d '\r' | grep -qx 'big file.bin'; then
    echo "FAIL: restore wrote over the phone's own BIG FILE.BIN"
    sh_phone "ls -la '$R/Download/ph e2e'"
    exit 1
  fi
  echo "restore again kept the phone's files"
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
  restore "$B"
  same_files after
  if sh_phone "ls '$R/Pictures/.thumbnails' 2>/dev/null" | grep -q t.jpg; then
    echo "FAIL: .thumbnails was restored"; exit 1
  fi
  wait_for_media "e2e photo.jpg"
  if [ "$label" = plain ]; then
    restore_again "$B"
  fi
  echo "round trip '$label' OK"
}

# Excluded folders are skipped by the phone's own tar (or, on an old one, by the computer);
# their neighbours must all arrive.
exclude_round_trip() {
  local D="$R/Download/ph e2e" B
  sh_phone "rm -rf '$D'; mkdir -p '$D/b [xy]' '$D/b x' '$D/b [xy] 2' '$D/it'\\''s'"
  sh_phone "for d in 'b [xy]' 'b x' 'b [xy] 2' 'it'\\''s'; do echo 1 > \"$D/\$d/f.txt\"; done; echo 1 > '$D/no.iso'; echo 1 > '$D/yes.txt'"
  if sh_phone "tar -c -f - --exclude ./x -C '$D' ./yes.txt" > "$OUT/probe.tar" && tar -tf "$OUT/probe.tar" | grep -q yes.txt; then
    echo "this phone's tar knows --exclude"
  else
    echo "this phone's tar has no --exclude: the computer filters"
  fi
  "$PH" backup -d "$S" --to "$OUT/exclude" --only files --no-encrypt \
    --exclude 'Download/ph e2e/b [xy]' --exclude "Download/ph e2e/it's" --exclude '*.iso'
  B="$(ls -d "$OUT/exclude"/phonehop_*)"
  zstd -dc "$B"/media/Download.0001.tar.zst | tar -tf - | grep -E 'ph e2e/.*[^/]$' | grep -E '\.(txt|iso)$' | sort > "$OUT/kept.txt"
  printf '%s\n' 'Download/ph e2e/b [xy] 2/f.txt' 'Download/ph e2e/b x/f.txt' 'Download/ph e2e/yes.txt' | sort | diff - "$OUT/kept.txt"
  # A file the phone's tar was told to skip but sent anyway would be counted twice.
  grep -q '[^0-9]3 skipped by exclude rules' "$B/report.json" || {
    echo "FAIL: 3 files should be counted as skipped"; cat "$B/report.json"; exit 1
  }
  sh_phone "rm -rf '$D'"
  echo "exclude round trip OK"
}

# The characters of ASCII that this phone refuses in the name of a new file, each as its number.
# Not `/`, which no name has.
refused_characters() {
  "$ADB" -s "$S" shell sh <<'EOF' | tr -d '\r' | paste -s -d ' ' -
cd /storage/emulated/0/Download || exit 1
i=1
while [ $i -le 127 ]; do
  name="$(printf "odd\\$(printf %03o $i)name")"
  if [ $i != 47 ]; then
    if (: > "$name") 2>/dev/null; then rm -f "$name"; else echo $i; fi
  fi
  i=$((i + 1))
done
EOF
}

# Whether a restore found the four files of each of the three folders on the phone.
found_all_again() { # found_all_again LOG
  ! grep -E '[1-9][0-9]* files restored' "$1" &&
    [ "$(sed '1,/^Summary:/d' "$1" | grep -c 'ph e2e.* 0 files restored.* 4 already there')" = 3 ]
}

# Three folders of four files, with spaces at the ends, line breaks, carriage returns and a `?` in
# their names. From Android 11 on, shared storage refuses new files with such a path, apart from
# the spaces. A phone that was updated from an older Android has some, so root makes them there,
# as the files of the same user as all others.
make_odd_names() {
  local in="$R" sh="sh" owner=""
  if [ "$SDK" -ge 30 ]; then
    in=/data/media/0 sh="su 0 sh"
    sh_phone "touch $R/Download/ph-owner"
    owner="$(sh_phone "su 0 stat -c %u:%g $in/Download/ph-owner" | tr -d '\r')"
    sh_phone "rm $R/Download/ph-owner"
  fi
  # shellcheck disable=SC2086
  "$ADB" -s "$S" shell $sh <<EOF
cd $in || exit 1
for d in 'ph e2e ' \$'ph e2e\nDCIM' \$'ph e2e\r'; do
  mkdir "\$d" && echo 1 > "\$d"/\$'a\nb.txt' && echo 2 > "\$d/a?b.txt" &&
    echo 3 > "\$d"/\$'c\r.txt' && echo 4 > "\$d/ d " || exit 1
done
[ -z "$owner" ] || { chown -R $owner 'ph e2e'* && chmod -R u+rwX 'ph e2e'* && restorecon -R 'ph e2e'*; }
EOF
}

# Each odd folder is one folder, and a second restore finds every file on the phone again. Where
# the phone refuses such names, the files come under others, and none is lost.
odd_names_round_trip() {
  local B before after refused="" path="%n"
  sh_phone "rm -rf $R/'ph e2e'*"
  [ "$SDK" -lt 30 ] || { refused="$(seq 1 31 | paste -s -d ' ' -) 34 42 58 60 62 63 92 124 127" path=""; }
  after="$(refused_characters)"
  [ "$after" = "$refused" ] || {
    echo "FAIL: this phone refuses the characters '$after', not '$refused'"; exit 1
  }
  # Sizes, dates and what is in them; the names, too, where the phone keeps them.
  local look="cd $R && find 'ph e2e'* -type f -exec stat -c '%s %Y $path' {} + | sort; cat 'ph e2e'*/* | sort"
  make_odd_names
  before="$(sh_phone "$look")"
  [ "$(sh_phone "cd $R && find 'ph e2e'* -type f -print0" | tr -cd '\0' | wc -c | tr -d ' ')" = 12 ] || {
    echo "FAIL: could not make files with odd names: $before"; exit 1
  }
  "$PH" backup -d "$S" --to "$OUT/odd" --only files --no-encrypt
  B="$(ls -d "$OUT/odd"/phonehop_*)"
  restore "$B" 2>&1 | tee "$OUT/odd.log"
  found_all_again "$OUT/odd.log" || { echo "FAIL: a restore sent files that are there"; exit 1; }
  sh_phone "rm -rf $R/'ph e2e'*"
  restore "$B" 2>&1 | tee "$OUT/odd.log"
  after="$(sh_phone "$look")"
  diff <(echo "$before") <(echo "$after") || { echo "FAIL: files with odd names differ"; exit 1; }
  # Two folders, and three files in each of the three.
  after="$(sed '1,/^Summary:/d' "$OUT/odd.log" | grep -c ' is now .*: Android 11 and later refuse its old name' || true)"
  [ "$after" = "$([ "$SDK" -lt 30 ] && echo 0 || echo 11)" ] || {
    echo "FAIL: the report names $after new names"; exit 1
  }
  restore "$B" 2>&1 | tee "$OUT/odd.log"
  found_all_again "$OUT/odd.log" || { echo "FAIL: a second restore sent files again"; exit 1; }
  sh_phone "rm -rf $R/'ph e2e'*"
  echo "round trip of odd names OK"
}

# Waits until adb can talk to the phone, at most a minute.
wait_for_phone() {
  local i
  for i in $(seq 1 60); do
    [ "$("$ADB" -s "$S" get-state 2>/dev/null)" = device ] && return 0
    sleep 1
  done
  return 1
}

# Why the emulator was lost: the logs of both sides, and whether plain adb can read the file.
PLAIN_GOT=0 PLAIN_LOST=0
why_lost() { # why_lost FILE SIZE   (FILE may be "")
  echo "--- adb's log on this computer:"
  tail -n 10 "${TMPDIR:-/tmp}/adb.$(id -u).log" || true
  if ! wait_for_phone; then echo "--- the phone did not come back within a minute"; return; fi
  echo "--- the phone: how long it and adbd have been running, memory, adbd's log, crashes"
  sh_phone "uptime; ps -A -o PID,ETIME,NAME | grep -w adbd; head -n 3 /proc/meminfo" || true
  sh_phone "logcat -d -b all -v time -s adbd:V lowmemorykiller:V tombstoned:V DEBUG:V am_kill:V | tail -n 25" || true
  [ -n "$1" ] || return 0
  echo "--- the same file ($2 bytes) with plain adb, without phonehop:"
  local try got
  for try in 1 2 3; do
    wait_for_phone || true
    got=$({ "$ADB" -s "$S" shell -T "cat '$1'" || echo "adb: exit $?" >&2; } | wc -c | tr -d ' ')
    echo "try $try: $got bytes"
    if [ "$got" = "$2" ]; then PLAIN_GOT=$((PLAIN_GOT + 1)); else PLAIN_LOST=$((PLAIN_LOST + 1)); fi
  done
  wait_for_phone || true
}

# Runs phonehop with a lot of data. Some emulators on GitHub lose their connection then, for
# phonehop and for plain adb: see "Emulator tests" in docs/development.md. Cause unknown.
# So it may try again. What phonehop does with a lost phone is tested elsewhere.
# Returns 75 when phonehop lost the phone every time, and plain adb lost it more often than not.
heavy() { # heavy FILE SIZE ARGUMENTS…   (FILE: what to try with plain adb, or "")
  local try code file="$1" size="$2"
  shift 2
  PLAIN_GOT=0 PLAIN_LOST=0
  for try in 1 2 3; do
    code=0
    "$PH" "$@" > "$OUT/heavy.log" 2>&1 || code=$?
    cat "$OUT/heavy.log"
    grep -qE "connection to phone .* was lost|disconnected" "$OUT/heavy.log" || return "$code"
    echo "--- the emulator was lost (try $try, exit $code)"
    why_lost "$file" "$size"
    echo "---"
    [ "$code" != 0 ] || return 0
  done
  [ "$PLAIN_LOST" -le "$PLAIN_GOT" ] || return 75
  return "$code"
}

# A file of more than 2 GiB, where sizes no longer fit into 32 bits. It is nearly all zeros, so
# it takes no space on the computer. Marks at its start, at 2 GiB and at its end show whether
# every byte is in its place.
big_file_round_trip() {
  local D="$R/Download/ph e2e" B before after size=2202009604 code=0
  sh_phone "rm -rf '$D'; mkdir -p '$D'"
  # Not with dd: the one of Android 9 has no conv=notrunc.
  sh_phone "cd '$D' && echo start > big && truncate -s 2147483648 big && echo '2 GiB' >> big && truncate -s 2202009600 big && echo end >> big && echo small > small"
  before="$(sh_phone "cd '$D' && stat -c '%s %n' big small && sha256sum big small")"
  grep -q "^$size big" <<<"$before" || { echo "FAIL: could not make the big file: $before"; exit 1; }
  heavy "$D/big" "$size" backup -d "$S" --to "$OUT/big" --only files --no-encrypt || code=$?
  if [ "$code" = 75 ]; then
    local why="this emulator loses its connection while the file is read, with plain adb too ($PLAIN_LOST of $((PLAIN_LOST + PLAIN_GOT)) times)"
    echo "NOT CHECKED: a file of more than 2 GiB: $why"
    [ -z "${GITHUB_ACTIONS:-}" ] || echo "::warning title=File of more than 2 GiB not checked::$why"
    sh_phone "rm -rf '$D'"
    rm -rf "$OUT/big"
    return 0
  fi
  [ "$code" = 0 ] || { echo "FAIL: backup of a file of more than 2 GiB (exit $code)"; exit 1; }
  B="$(ls -d "$OUT/big"/phonehop_* | tail -1)"
  sh_phone "rm -rf '$D'"
  heavy "" 0 restore -d "$S" --yes "$B"
  after="$(sh_phone "cd '$D' && stat -c '%s %n' big small && sha256sum big small")"
  diff <(echo "$before") <(echo "$after")
  sh_phone "rm -rf '$D'"
  rm -rf "$OUT/big"
  echo "round trip of a file of more than 2 GiB OK"
}

wait_for_storage
round_trip plain --no-encrypt
export PHONEHOP_PASSWORD="e2e secret"
round_trip encrypted
unset PHONEHOP_PASSWORD
exclude_round_trip
odd_names_round_trip
big_file_round_trip
wipe
echo "E2E OK"
