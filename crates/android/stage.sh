#!/usr/bin/env bash
# Run in a private Linux directory (including WSL) with curl, dpkg-deb and fonts-dejavu-core.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
stage="$work/stage"
assets="$stage/assets"
libs="$stage/lib/arm64-v8a"
prefix="$work/out/data/data/com.termux/files/usr"
mkdir -p "$assets/keymaps" "$assets/licenses" "$libs"
if [[ -n "${TERMUX_CACHE:-}" ]]; then
    mkdir -p "$TERMUX_CACHE"
fi
echo "Building private device staging tree in $work"
while read -r path hash rest; do
    [[ "$path" == pool/main/* ]] || continue
    echo "Verifying $path"
    deb="$work/package.deb"
    if [[ -n "${TERMUX_DEBS:-}" && -f "$TERMUX_DEBS/$(basename "$(dirname "$path")").deb" ]]; then
        cp "$TERMUX_DEBS/$(basename "$(dirname "$path")").deb" "$deb"
    elif [[ -n "${TERMUX_CACHE:-}" && -f "$TERMUX_CACHE/$hash.deb" ]]; then
        cp "$TERMUX_CACHE/$hash.deb" "$deb"
    else
        curl -fsSL --retry 2 "https://packages.termux.dev/apt/termux-main/$path" -o "$deb"
    fi
    echo "$hash  $deb" | sha256sum --check --status || { echo "Checksum mismatch for $path" >&2; exit 1; }
    if [[ -n "${TERMUX_CACHE:-}" && ! -f "$TERMUX_CACHE/$hash.deb" ]]; then
        cp "$deb" "$TERMUX_CACHE/$hash.deb"
    fi
    dpkg-deb -x "$deb" "$work/out"
done < "$here/packages.txt"
cp "$here/packages.txt" "$assets/packages.txt"
# Android has no /etc/resolv.conf, and this one belongs to another app. Guests find no names without it, so QEMU gets to
# look for the file that EmuPilot puts into the folder of each machine. The text keeps its length.
theirs=/data/data/com.termux/files/usr/etc/resolv.conf
ours=.resolv.conf
slirp=$(readlink -f "$prefix/lib/libslirp.so")
test "$(grep -aoF "$theirs" "$slirp" | wc -l)" = 1
LC_ALL=C sed -i "s|$theirs|$ours$(printf '\\x00%.0s' $(seq $((${#theirs} - ${#ours}))))|" "$slirp"
test "$(grep -aoF "$theirs" "$slirp" | wc -l)" = 0
while read -r name; do
    case "$name" in
        qemu-*) cp "$prefix/bin/$name" "$libs/lib$name.so" ;;
        lib*.so) cp -L "$prefix/lib/$name" "$libs/$name" ;;
        lib*.so.*)
            cp -L "$prefix/lib/$name" "$libs/$name.so"
            echo "$name" >> "$assets/aliases" ;;
        *) echo "Unknown library name $name" >&2; exit 1 ;;
    esac
done < "$here/libraries.txt"
for file in edk2-x86_64-code.fd edk2-x86_64-secure-code.fd edk2-i386-vars.fd edk2-aarch64-code.fd edk2-arm-vars.fd edk2-licenses.txt bios-256k.bin kvmvapic.bin linuxboot_dma.bin vgabios-stdvga.bin vgabios-virtio.bin vgabios-vmware.bin vgabios-cirrus.bin vgabios-ramfb.bin efi-virtio.rom efi-e1000.rom efi-e1000e.rom efi-rtl8139.rom efi-pcnet.rom efi-ne2k_pci.rom efi-vmxnet3.rom pxe-eepro100.rom keymaps/en-us; do
    cp "$prefix/share/qemu/$file" "$assets/$file"
done
for file in "$prefix"/share/doc/*/copyright; do
    if [[ -f "$file" ]]; then
        cp -L "$file" "$assets/licenses/$(basename "$(dirname "$file")").txt"
    fi
done
cp /usr/share/fonts/truetype/dejavu/DejaVuSans.ttf "$assets/fallback.ttf"
cp /usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf "$assets/mono.ttf"
cp /usr/share/doc/fonts-dejavu-core/copyright "$assets/font-license.txt"
cp /usr/share/common-licenses/GPL-2 "$assets/QEMU-COPYING"
echo "Stage ready in $stage"
