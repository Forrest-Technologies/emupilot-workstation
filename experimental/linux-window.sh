#!/usr/bin/env bash
# Internal entry point of the disposable container. Never install packages on the host.
set -euo pipefail
[[ ${1:-} == --container && $PWD == /work ]]
export DEBIAN_FRONTEND=noninteractive PYTHONWARNINGS=error
apt-get update -qq
apt-get install --no-install-recommends -y git lld clang python3 curl ca-certificates libc6-dev \
    libbrotli-dev libwayland-dev libfreetype-dev libharfbuzz-dev libfontconfig-dev libxkbcommon-dev libxcb1-dev \
    libxcb-randr0-dev libvulkan1 mesa-vulkan-drivers fonts-dejavu-core python3-pil >/tmp/packages.log
tool=$(mktemp -d)
python3 experimental/toolchain.py "$tool" | tee "$tool/identity"
head -2 target/experimental/toolchains.txt | cmp - "$tool/identity"
PYTHONPATH=experimental python3 -B - <<'PY'
import hashlib
import json
import platform
import zipfile
from pathlib import Path

from toolchain import fetch

release = Path("/tmp/wgpu.json")
fetch("https://api.github.com/repos/gfx-rs/wgpu-native/releases/latest", release)
metadata = json.loads(release.read_bytes())
name = f"wgpu-linux-{platform.machine()}-release.zip"
asset, = [item for item in metadata["assets"] if item["name"] == name]
archive = Path("/tmp/wgpu.zip")
fetch(asset["browser_download_url"], archive)
if "sha256:" + hashlib.sha256(archive.read_bytes()).hexdigest() != asset["digest"]:
    raise SystemExit("Invalid wgpu-native release digest")
print("wgpu-native", metadata["tag_name"], asset["digest"])
with zipfile.ZipFile(archive) as bundle:
    for member in ("include/webgpu/webgpu.h", "include/webgpu/wgpu.h", "lib/libwgpu_native.so"):
        bundle.extract(member, "/usr/local")
PY
ldconfig
bash experimental/build-window.sh "$tool" "$PWD/target/experimental"
if [[ -d /out ]]; then
    cp "$PWD/target/experimental/emupilot-blood" "$PWD/target/experimental/ui-dependencies.lock" /out/
fi
export XDG_RUNTIME_DIR
XDG_RUNTIME_DIR=$(mktemp -d)
python3 -B experimental/check-window.py
