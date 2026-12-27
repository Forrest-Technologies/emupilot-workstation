#!/usr/bin/env bash
# Assembles the complete device package on a disposable Linux runner and checks it.
#   VERSION    the release version, such as 0.1.1 or 0.1.1-preview.2. Leave it out for a test build.
#   KEYSTORE   a PKCS12 file with the release key "release", and KEYSTORE_PASSWORD. Without them the
#              package is signed with a throwaway key, and it cannot update an installed release.
#   LICENSES   the license texts of the Rust libraries, from .github/licenses.sh, to go into the package.
#   OUT        where to put the signed package. Defaults to a temporary directory.
set -euo pipefail
tools="$ANDROID_HOME/build-tools/36.0.0"
platform="$ANDROID_HOME/platforms/android-36/android.jar"
work=$(mktemp -d)
export TMPDIR="$work"
out=${OUT:-$work/out}
mkdir -p "$out"
bash crates/android/stage.sh
stage=$(find "$work" -mindepth 2 -maxdepth 2 -type d -name stage -print -quit)
test -n "$stage"
iso=alpine-standard-3.25.1-aarch64.iso
curl -fLsS --retry 3 "https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/aarch64/$iso" -o "$stage/assets/alpine.iso"
echo "81f50cab6bf7737a24e5fcac660d70fac1109f713d00856997177f8d3e37cd45  $stage/assets/alpine.iso" | sha256sum -c -
bsdtar -xf "$stage/assets/alpine.iso" -C "$work" boot/vmlinuz-lts boot/initramfs-lts
cp "$work"/boot/{vmlinuz-lts,initramfs-lts} "$stage/assets/"
if [[ -n "${LICENSES:-}" ]]; then
    cp "$LICENSES" "$stage/assets/licenses/rust-libraries.txt"
fi
cp target/aarch64-linux-android/release/libemupilot_android.so "$stage/lib/arm64-v8a/"
# Android only lets apps start programs that came as libraries.
cp target/aarch64-linux-android/release/emupilot-space "$stage/lib/arm64-v8a/libemupilot_space.so"
mkdir "$work/classes"
javac -encoding UTF-8 -Xlint:all,-options -Werror -source 11 -target 11 -classpath "$platform" -d "$work/classes" \
    crates/android/java/com/forresttechnologies/emupilot/*.java
find "$work/classes" -name '*.class' -exec "$tools/d8" --release --min-api 28 --lib "$platform" --output "$stage" {} +
"$tools/aapt2" compile --dir crates/android/res -o "$work/res.zip"
manifest=crates/android/AndroidManifest.xml
if [[ -n "${VERSION:-}" ]]; then
    # Android installs an update only when its versionCode is higher: 1.2.3-preview.4 is 10203 04, 1.2.3 is 10203 99.
    if [[ ! "$VERSION" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)(-preview\.([0-9]{1,2}))?$ ]] || [[ "${BASH_REMATCH[5]}" == 99 ]]; then
        echo "The version '$VERSION' is not of the form 1.2.3 or 1.2.3-preview.4." >&2
        exit 1
    fi
    code=$(( (10#${BASH_REMATCH[1]} * 10000 + 10#${BASH_REMATCH[2]} * 100 + 10#${BASH_REMATCH[3]}) * 100 + 10#${BASH_REMATCH[5]:-99} ))
    sed -e "s/android:versionCode=\"[0-9]*\"/android:versionCode=\"$code\"/" \
        -e "s/android:versionName=\"[^\"]*\"/android:versionName=\"$VERSION\"/" "$manifest" > "$work/AndroidManifest.xml"
    manifest="$work/AndroidManifest.xml"
fi
"$tools/aapt2" link -I "$platform" --manifest "$manifest" -o "$work/raw.apk" "$work/res.zip"
(cd "$stage" && zip -q -r "$work/raw.apk" assets lib classes.dex -n .iso)
"$tools/zipalign" -P 16 -f 4 "$work/raw.apk" "$work/aligned.apk"
if [[ -n "${KEYSTORE:-}" ]]; then
    "$tools/apksigner" sign --ks "$KEYSTORE" --ks-pass env:KEYSTORE_PASSWORD --ks-key-alias release --out "$out/emupilot.apk" "$work/aligned.apk"
else
    keytool -genkeypair -keystore "$work/test.p12" -storepass android -alias test -keyalg RSA -keysize 3072 -validity 7 -dname 'CN=EmuPilot CI only'
    "$tools/apksigner" sign --ks "$work/test.p12" --ks-pass pass:android --out "$out/emupilot.apk" "$work/aligned.apk"
fi
"$tools/apksigner" verify --verbose --print-certs "$out/emupilot.apk"
"$tools/zipalign" -c -P 16 4 "$out/emupilot.apk"
"$tools/aapt2" dump badging "$out/emupilot.apk" | sed -n 1p
for binary in qemu-system-aarch64 qemu-system-x86_64 qemu-img emupilot_android emupilot_space; do
    unzip -tq "$out/emupilot.apk" "lib/arm64-v8a/lib$binary.so"
done
unzip -tq "$out/emupilot.apk" classes.dex
sha256sum "$out/emupilot.apk"
