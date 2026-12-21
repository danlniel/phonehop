#!/usr/bin/env bash
# Builds the e2e test app org.phonehop.e2e: base.apk + split_config.de.apk, debuggable (run-as),
# requests CAMERA; its one activity (Probe.java, beside this script) reports what the app can
# read and its ANDROID_ID. Needs a JDK (javac, keytool) and build-tools with d8.
# Usage: build-test-apk.sh OUT_DIR [VERSION_CODE] [KEYSTORE]
# The same KEYSTORE signs every build that must update an installed copy; without one a
# throw-away key is made (a different signer each run).
set -euo pipefail
OUT="$1"
VC="${2:-1}"
KS="${3:-}"
SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:?set ANDROID_HOME}}"
BT="$(ls -d "$SDK"/build-tools/* | sort -V | tail -1)"
JAR="$(ls -d "$SDK"/platforms/android-* | sort -V | tail -1)/android.jar"
HERE="$(cd "$(dirname "$0")" && pwd)"
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT
mkdir -p "$W/res/values" "$W/res/values-de" "$OUT"
cat > "$W/AndroidManifest.xml" <<EOF
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="org.phonehop.e2e" android:versionCode="$VC" android:versionName="1.$VC">
  <uses-sdk android:minSdkVersion="28" android:targetSdkVersion="34"/>
  <uses-permission android:name="android.permission.CAMERA"/>
  <application android:label="@string/app_name" android:debuggable="true">
    <activity android:name=".Probe" android:exported="true"
        android:theme="@android:style/Theme.NoDisplay"/>
  </application>
</manifest>
EOF
printf '<resources><string name="app_name">phonehop e2e</string></resources>\n' > "$W/res/values/strings.xml"
printf '<resources><string name="app_name">phonehop e2e (de)</string></resources>\n' > "$W/res/values-de/strings.xml"
"$BT/aapt2" compile --dir "$W/res" -o "$W/res.zip"
"$BT/aapt2" link -o "$W/base.apk" -I "$JAR" --manifest "$W/AndroidManifest.xml" \
  --split "$W/split_de.apk:de" "$W/res.zip"
mkdir -p "$W/classes" "$W/dex"
javac --release 11 -nowarn -classpath "$JAR" -d "$W/classes" "$HERE/Probe.java"
"$BT/d8" --min-api 28 --lib "$JAR" --output "$W/dex" "$W"/classes/org/phonehop/e2e/*.class
(cd "$W/dex" && zip -q -X "$W/base.apk" classes.dex)
if [ -z "$KS" ]; then
  KS="$W/e2e.jks"
fi
if [ ! -f "$KS" ]; then
  keytool -genkeypair -keystore "$KS" -storepass phonehop -keypass phonehop -alias e2e \
    -keyalg RSA -keysize 2048 -validity 3650 -dname "CN=phonehop e2e" >/dev/null 2>&1
fi
sign() {
  "$BT/zipalign" -f 4 "$W/$1" "$W/aligned-$1"
  "$BT/apksigner" sign --ks "$KS" --ks-pass pass:phonehop --key-pass pass:phonehop \
    --v4-signing-enabled false --out "$OUT/$2" "$W/aligned-$1"
}
sign base.apk base.apk
sign split_de.apk split_config.de.apk
ls -l "$OUT"
