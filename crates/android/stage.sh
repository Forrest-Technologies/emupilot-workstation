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
echo "Building private device staging tree in $work"
while read -r path hash rest; do
    [[ "$path" == pool/main/* ]] || continue
    echo "Verifying $path"
    deb="$work/package.deb"
    if [[ -n "${TERMUX_DEBS:-}" && -f "$TERMUX_DEBS/$(basename "$(dirname "$path")").deb" ]]; then
        cp "$TERMUX_DEBS/$(basename "$(dirname "$path")").deb" "$deb"
    else
        curl -fsSL --retry 2 "https://packages.termux.dev/apt/termux-main/$path" -o "$deb"
    fi
    echo "$hash  $deb" | sha256sum --check --status
    dpkg-deb -x "$deb" "$work/out"
done < "$here/packages.txt"
cp "$here/packages.txt" "$assets/packages.txt"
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
for file in edk2-x86_64-code.fd edk2-i386-vars.fd bios-256k.bin vgabios-stdvga.bin kvmvapic.bin linuxboot_dma.bin efi-e1000e.rom edk2-aarch64-code.fd edk2-arm-vars.fd edk2-licenses.txt keymaps/en-us vgabios-virtio.bin efi-virtio.rom; do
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
