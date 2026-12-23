#!/bin/bash
# Runs an old and a new phonehop (built with --features fake) on the same fake phones and
# compares texts, JSON events, exit codes, backups and the restored phone.
# Usage: compare.sh OLD_BINARY NEW_BINARY
# Exit code, as with diff: 0 same outputs, 1 they differ, 2 cannot compare.
set -euo pipefail
stop() { echo "cannot compare: $*" >&2; exit 2; }
[ $# = 2 ] || stop "usage: compare.sh OLD_BINARY NEW_BINARY"
old=$1 new=$2
for b in "$old" "$new"; do [ -f "$b" ] && [ -x "$b" ] || stop "$b is no program; did its build fail?"; done
if cmp -s "$old" "$new"; then
  stop "OLD and NEW are the same program, which would prove nothing. The second build probably wrote over the first: give each build its own CARGO_TARGET_DIR."
fi
command -v zstd > /dev/null || stop "zstd is not installed"
# Whatever ends the script before the comparison is a 2, never a "same" or a "differs".
w=$(mktemp -d) || stop "no temporary folder"
result=2; trap 'rm -rf "$w"; exit $result' EXIT
p=$w/phone; mkdir -p "$p/DCIM/Camera" "$p/Download/a b" "$p/Notes" "$w/empty"
head -c 3000000 /dev/zero | tr '\0' 'x' > "$p/DCIM/Camera/big.mp4"
echo one > "$p/DCIM/Camera/it's.jpg"; echo two > "$p/Download/a b/x.iso"; echo three > "$p/Notes/n.txt"
find "$p" -exec touch -t 202601020304.05 {} +
echo '[{"package":"com.example.chat","version_code":7,"version_name":"1.7","splits":["de"],"installer":"com.android.vending","min_sdk":26,"target_sdk":34,"requested":["android.permission.CAMERA"],"granted":["android.permission.CAMERA"],"signer":"s1"}]' > "$w/apps.json"
export PHONEHOP_TEST_WORK_FACTOR=1
tidy() { sed -E "s#$w/(old|new)#OUT#g; s/20[0-9]{2}-[0-9]{2}-[0-9]{2}T[0-9:]{8}Z/TIME/g; s/phonehop_[0-9]{8}-[0-9]{6}Z/phonehop_STAMP/g"; }
one() { # one SIDE BINARY: every command, its output and exit code
  local o=$w/$1 b=$2; mkdir -p "$o/state" "$o/out" "$o/restored"
  export PHONEHOP_STATE_DIR=$o/state PHONEHOP_FAKE_DEVICE=$p
  run() { local n=$1; shift; set +e; "$b" "$@" > "$o/out/$n.out" 2> "$o/out/$n.err" < /dev/null; local c=$?; echo "exit $c" >> "$o/out/$n.out"; set -e; [ $c -lt 126 ] || stop "$b was killed or did not start ($n, exit $c)"; }
  run devices devices; grep -q FAKE01 "$o/out/devices.out" || stop "$b does not find the fake phone; build it with --features fake"
  export PHONEHOP_FAKE_APPS=$w/apps.json
  run check check; run check-apps check --apps; run check-json check --json
  run plain backup --no-encrypt --exclude 'Download/*/*.iso' --to "$o/plain"
  run plain-json backup --no-encrypt --json --to "$o/json"
  PHONEHOP_PASSWORD=pw run sealed backup --to "$o/sealed"
  run bad-app backup --no-encrypt --apps com.not.there --to "$o/none"
  local bk; bk=$(echo "$o"/plain/phonehop_*); local se; se=$(echo "$o"/sealed/phonehop_*)
  run inspect inspect "$bk"; run inspect-json inspect --json "$bk"; run verify verify "$bk"; run verify-json verify --json "$bk"
  run verify-sealed verify "$se"; PHONEHOP_PASSWORD=no run verify-wrong verify "$se"; PHONEHOP_PASSWORD=pw run verify-pw verify "$se"
  unset PHONEHOP_FAKE_APPS; export PHONEHOP_FAKE_DEVICE=$w/empty
  PHONEHOP_FAKE_DUMP=$o/restored PHONEHOP_FAKE_DUMP_APPS=$o/out/apps-after.json run restore restore "$bk" --yes
  run restore-json restore "$bk" --yes --json --only photos,files
  export PHONEHOP_FAKE_DEVICE=$p; run restore-again restore "$bk" --yes
  local part; part=$(ls "$bk"/media/DCIM.*); printf X | dd of="$part" bs=1 seek=100 conv=notrunc 2> /dev/null
  run damaged verify "$bk"; run restore-damaged restore "$bk" --yes
  (cd "$o" && find plain json restored -type f ! -name 'checksums.sha256' ! -name '*.zst' ! -name '*.json' -exec shasum {} + | sort -k2; find plain json sealed -type f | sort) | tidy > "$o/out/files.txt"
  for f in "$o"/{plain,json}/phonehop_*/manifest.json; do sed -E 's/"(sha256|bytes)": .*//' "$f" | tidy; done > "$o/out/manifests.txt"
  for f in "$o"/json/phonehop_*/media/*.zst "$o"/json/phonehop_*/apps/*/*.zst; do echo "$f" | tidy; zstd -dc "$f" | tar -tvf -; done > "$o/out/parts.txt" 2>&1
  for f in "$o"/out/*; do tidy < "$f" > "$f.t" && mv "$f.t" "$f"; done
}
(one old "$old") & a=$!; (one new "$new") & b=$!
ended=; wait $a || ended="OLD"; wait $b || ended="${ended:+$ended and }NEW"
[ -z "$ended" ] || stop "the commands did not run to their end with $ended"
code=0; diff -r "$w/old/out" "$w/new/out" || code=$?
[ $code != 0 ] || echo "same: $(ls "$w/new/out" | wc -l | tr -d ' ') outputs, $(cat "$w"/new/out/* | wc -l | tr -d ' ') lines"
[ -z "${SHOW:-}" ] || (cd "$w/new/out"; grep -H '^exit' *.out; head -5 restore.err files.txt parts.txt)
result=$code
