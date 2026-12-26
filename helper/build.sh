#!/usr/bin/env bash
# Builds helper.dex, the program that phonehop runs on the phone as adb's shell.
# Usage: helper/build.sh OUT_DIR
# The versions are pinned: CI builds it again and the bytes must be the same.
set -euo pipefail
OUT="$1"
TOOLS=36.0.0
PLATFORM=android-36
SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:?set ANDROID_HOME}}"
JAR="$SDK/platforms/$PLATFORM/android.jar"
HERE="$(cd "$(dirname "$0")" && pwd)"
JAVAC="${JAVA_HOME:+$JAVA_HOME/bin/}javac"
case "$("$JAVAC" -version 2>&1)" in
  "javac 21."*) ;;
  *) echo "build.sh needs JDK 21, found: $("$JAVAC" -version 2>&1)" >&2; exit 1 ;;
esac
[ -f "$JAR" ] || { echo "missing $JAR: sdkmanager 'platforms;$PLATFORM' 'build-tools;$TOOLS'" >&2; exit 1; }
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT
mkdir -p "$W/stubs" "$W/classes" "$OUT"
"$JAVAC" --release 11 -g:none -nowarn -classpath "$JAR" -d "$W/stubs" \
  "$HERE/stubs/android/content/IContentProvider.java"
find "$HERE/src" -name '*.java' | LC_ALL=C sort > "$W/sources"
"$JAVAC" --release 11 -g:none -nowarn -classpath "$W/stubs:$JAR" -d "$W/classes" @"$W/sources"
find "$W/classes" -name '*.class' | LC_ALL=C sort > "$W/list"
# shellcheck disable=SC2046  # our own class names have no spaces
"$SDK/build-tools/$TOOLS/d8" --release --min-api 28 --lib "$JAR" --classpath "$W/stubs" \
  --output "$W" $(cat "$W/list")
mv "$W/classes.dex" "$OUT/helper.dex"
ls -l "$OUT/helper.dex"
