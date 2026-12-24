#!/usr/bin/env bash
# Validate a complete device package on a disposable Linux runner. No release key.
set -euo pipefail
tools="$ANDROID_HOME/build-tools/36.0.0"
work=$(mktemp -d)
export TMPDIR="$work"
bash crates/android/stage.sh
stage=$(find "$work" -mindepth 2 -maxdepth 2 -type d -name stage -print -quit)
test -n "$stage"
iso=alpine-standard-3.25.1-aarch64.iso
curl -fLsS --retry 3 "https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/aarch64/$iso" -o "$stage/assets/alpine.iso"
echo "81f50cab6bf7737a24e5fcac660d70fac1109f713d00856997177f8d3e37cd45  $stage/assets/alpine.iso" | sha256sum -c -
bsdtar -xf "$stage/assets/alpine.iso" -C "$work" boot/vmlinuz-lts boot/initramfs-lts
cp "$work"/boot/{vmlinuz-lts,initramfs-lts} "$stage/assets/"
cp target/aarch64-linux-android/release/libemupilot_android.so "$stage/lib/arm64-v8a/"
"$tools/aapt2" link -I "$ANDROID_HOME/platforms/android-36/android.jar" --manifest crates/android/AndroidManifest.xml -o "$work/raw.apk"
(cd "$stage" && zip -q -r "$work/raw.apk" assets lib -n .iso)
"$tools/zipalign" -P 16 -f 4 "$work/raw.apk" "$work/aligned.apk"
keytool -genkeypair -keystore "$work/test.p12" -storepass android -alias test -keyalg RSA -keysize 3072 -validity 7 -dname 'CN=EmuPilot CI only'
"$tools/apksigner" sign --ks "$work/test.p12" --ks-pass pass:android --out "$work/test.apk" "$work/aligned.apk"
"$tools/apksigner" verify --verbose "$work/test.apk"
"$tools/zipalign" -c -P 16 4 "$work/test.apk"
for binary in qemu-system-aarch64 qemu-system-x86_64 qemu-img emupilot_android; do
    unzip -tq "$work/test.apk" "lib/arm64-v8a/lib$binary.so"
done
sha256sum "$work/test.apk"
