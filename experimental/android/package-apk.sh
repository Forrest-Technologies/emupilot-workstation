#!/usr/bin/env bash
# Assembles, aligns, signs, and verifies the experimental Blood Android APK
# (package com.forresttechnologies.emupilot.blood) containing the Blood-compiled
# aarch64-linux-android native binaries.
#   VERSION           release version (e.g. 0.1.5 or 0.1.5-preview.14). Optional on PRs.
#   KEYSTORE          PKCS12 keystore with alias "release", plus KEYSTORE_PASSWORD.
#                     Without them, signs with an ephemeral CI test key.
#   LICENSES          optional LICENSES.txt path to bundle under assets/licenses/.
#   OUT               output directory for emupilot-blood.apk (default: target/experimental).
set -euo pipefail
tools="$ANDROID_HOME/build-tools/36.0.0"
platform="$ANDROID_HOME/platforms/android-36/android.jar"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
out=${OUT:-target/experimental}
mkdir -p "$out"

stage="$work/stage"
mkdir -p "$stage/lib/arm64-v8a" "$stage/assets/licenses"

# Android only executes binaries packaged under lib/<abi>/lib*.so.
cp target/experimental/emupilot-android "$stage/lib/arm64-v8a/libemupilot_android_blood.so"
cp target/experimental/emupilot-space "$stage/lib/arm64-v8a/libemupilot_space_blood.so"
cp target/experimental/emupilot-tools "$stage/lib/arm64-v8a/libemupilot_tools_blood.so"
cp target/experimental/toolchains.txt "$stage/assets/toolchains.txt"
cp LICENSE "$stage/assets/licenses/LICENSE"
if [[ -d target/experimental/blood-licenses ]]; then
    cp target/experimental/blood-licenses/* "$stage/assets/licenses/" || true
fi
if [[ -n "${LICENSES:-}" && -f "$LICENSES" ]]; then
    cp "$LICENSES" "$stage/assets/licenses/LICENSES.txt"
fi

mkdir -p "$work/classes"
javac -encoding UTF-8 -Xlint:all,-options -Werror -source 11 -target 11 \
    -classpath "$platform" -d "$work/classes" \
    experimental/android/apk/Main.java
find "$work/classes" -name '*.class' -exec "$tools/d8" --release --min-api 28 --lib "$platform" --output "$stage" {} +

manifest=experimental/android/apk/AndroidManifest.xml
if [[ -n "${VERSION:-}" ]]; then
    if [[ ! "$VERSION" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)(-preview\.([0-9]{1,2}))?$ ]] || [[ "${BASH_REMATCH[5]}" == 99 ]]; then
        echo "The version '$VERSION' is not of the form 1.2.3 or 1.2.3-preview.4." >&2
        exit 1
    fi
    code=$(( (10#${BASH_REMATCH[1]} * 10000 + 10#${BASH_REMATCH[2]} * 100 + 10#${BASH_REMATCH[3]}) * 100 + 10#${BASH_REMATCH[5]:-99} ))
    sed -e "s/android:versionCode=\"[0-9]*\"/android:versionCode=\"$code\"/" \
        -e "s/android:versionName=\"[^\"]*\"/android:versionName=\"$VERSION-blood\"/" \
        "$manifest" > "$work/AndroidManifest.xml"
    manifest="$work/AndroidManifest.xml"
fi

"$tools/aapt2" link -I "$platform" --manifest "$manifest" -o "$work/raw.apk"
(cd "$stage" && zip -q -r "$work/raw.apk" assets lib classes.dex)
"$tools/zipalign" -P 16 -f 4 "$work/raw.apk" "$work/aligned.apk"

if [[ -n "${KEYSTORE:-}" ]]; then
    "$tools/apksigner" sign --ks "$KEYSTORE" --ks-pass env:KEYSTORE_PASSWORD --ks-key-alias release \
        --out "$out/emupilot-blood.apk" "$work/aligned.apk"
else
    keytool -genkeypair -keystore "$work/test.p12" -storepass android -alias test -keyalg RSA -keysize 3072 -validity 7 -dname 'CN=EmuPilot Blood CI'
    "$tools/apksigner" sign --ks "$work/test.p12" --ks-pass pass:android \
        --out "$out/emupilot-blood.apk" "$work/aligned.apk"
fi

"$tools/apksigner" verify --verbose --print-certs "$out/emupilot-blood.apk"
"$tools/zipalign" -c -P 16 4 "$out/emupilot-blood.apk"
"$tools/aapt2" dump badging "$out/emupilot-blood.apk" | sed -n 1p
for binary in emupilot_android_blood emupilot_space_blood emupilot_tools_blood; do
    unzip -tq "$out/emupilot-blood.apk" "lib/arm64-v8a/lib$binary.so"
done
unzip -tq "$out/emupilot-blood.apk" classes.dex
sha256sum "$out/emupilot-blood.apk"
