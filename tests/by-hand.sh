#!/usr/bin/env bash
# Opens an encrypted backup without phonehop: with age, zstd and tar, the way the README.txt
# in every backup says. Usage: by-hand.sh PHONEHOP (built with --features fake)
# It needs age, zstd, python3 and sha256sum or shasum.
set -euo pipefail
PH="$1"
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# age asks for the password on the terminal and nowhere else, so it gets one.
age_d() { # age_d PASSWORD INPUT OUTPUT
  python3 -I - "$@" <<'P'
import os, pty, sys
password, source, target = sys.argv[1:]
pid, terminal = pty.fork()
if pid == 0:
    os.execvp("age", ["age", "-d", "-o", target, source])
said, asked = b"", False
while True:
    try:
        got = os.read(terminal, 1024)
    except OSError:  # Linux: the other side is closed
        break
    if not got:
        break
    said += got
    if not asked and b"assphrase" in said:
        os.write(terminal, password.encode() + b"\n")
        asked = True
code = os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
if code:
    sys.stderr.write(said.decode(errors="replace"))
sys.exit(code)
P
}

P="$W/phone"
mkdir -p "$P/DCIM/Camera" "$P/Download/a b" "$W/state" "$W/out"
head -c 3000000 /dev/urandom > "$P/DCIM/Camera/big.mp4"
echo one > "$P/DCIM/Camera/it's.jpg"
echo two > "$P/Download/a b/ünïcode 日本.txt"
find "$P" -exec touch -t 202001020304.05 {} +
export PHONEHOP_FAKE_DEVICE="$P" PHONEHOP_STATE_DIR="$W/state"
"$PH" devices | grep -q FAKE01 || fail "this program has no fake phone: build it with --features fake"
PHONEHOP_PASSWORD="by hand ü" "$PH" backup --to "$W/backup"
B="$(echo "$W"/backup/phonehop_*)"

grep -q 'age -d .*| zstd -d | tar -x' "$B/README.txt" || fail "the README.txt in the backup says something else"
(cd "$B" && if command -v sha256sum > /dev/null; then sha256sum -c checksums.sha256; else shasum -a 256 -c checksums.sha256; fi)

if age_d "wrong" "$B/manifest.json.age" "$W/wrong.json" 2> /dev/null; then fail "a wrong password opened the manifest"; fi
for f in manifest report; do
  age_d "by hand ü" "$B/$f.json.age" "$W/$f.json"
  python3 -I -m json.tool "$W/$f.json" > /dev/null || fail "$f.json is not JSON"
done
parts=0
for part in "$B"/media/*.tar.zst.age; do
  age_d "by hand ü" "$part" "$W/part.tar.zst"
  zstd -d < "$W/part.tar.zst" | tar -xf - -C "$W/out"
  rm "$W/part.tar.zst"
  parts=$((parts + 1))
done
diff -r "$P" "$W/out" || fail "the files are not the same"
[ -z "$(find "$W/out" -type f -newermt '2020-01-04' -print)" ] || fail "the dates are not kept"
echo "opened by hand: $parts parts, $(find "$W/out" -type f | wc -l | tr -d ' ') files, $(age --version)"
