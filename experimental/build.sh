#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
out="$PWD/target/experimental"
mkdir -p "$out" target/reference
export PYTHONWARNINGS=error
tool=$(mktemp -d)
trap 'rm -rf "$tool"' EXIT
python3 experimental/toolchain.py "$tool" | tee "$out/toolchains.txt"
mkdir -p "$out/blood-licenses"
cp "$tool"/{LICENSE,THIRD-PARTY-NOTICES.md,UNICODE-LICENSE.txt} "$out/blood-licenses/"
rustc --version >> "$out/toolchains.txt"
git rev-parse HEAD >> "$out/toolchains.txt"
(
    cd experimental/blood
    python3 ../diagnostics.py "$tool/blood" "$out/blood-bench"
)
if [[ $(uname -s) == Darwin ]]; then
    # Resolve the native UI against this exact compiler in a fresh workspace.
    stage="$tool/workspace"
    mkdir -p "$stage"/{blood,workstation}
    cp experimental/blood/{agent_files,appliance,descriptor,ova,vmx,base64,binary,cache,catalog,cloud,configuration,devices,discovery,distribution,export,files,guest,hardware,home,import,keys,lan,launch,model,monitor,networks,options,ovf,rfb,runtime,seed,settings,setup,snapshot,tools,volume}.blood "$stage/blood/"
    echo 'Package { name: "emupilot", ffi: Ffi {} }' > "$stage/blood/package.blood"
    cp experimental/workstation/*.blood "$stage/workstation/"
    echo 'Workspace { members: ["blood", "workstation"] }' > "$stage/workspace.blood"
    python3 - "$stage/workstation/live.blood" <<'PYTHON'
import json, sys, tomllib
from pathlib import Path
source = Path(sys.argv[1])
version = tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]
text = source.read_text()
if text.count('"workspace-development"') != 1:
    raise SystemExit("Missing Tools version in Blood workstation")
source.write_text(text.replace('"workspace-development"', json.dumps(version)))
PYTHON
    gate="$PWD/experimental/diagnostics.py"
    (cd "$stage" && python3 "$gate" "$tool/blood" "$out/emupilot-blood" workstation.main)
    cp "$stage/package.lock" "$out/ui-dependencies.lock"
fi
# Resolve the reference against the application lock without adding a workspace member.
python3 .github/check-cargo.py fetch --locked --target "$(rustc -vV | awk '/^host:/ {print $2}')"
cp experimental/reference.toml target/reference/Cargo.toml
# Mirror the current release profile, including LTO and symbol stripping.
awk '/^\[/{copy = ($0 == "[profile.release]")} copy' Cargo.toml > "$out/profile.toml"
cat "$out/profile.toml" >> target/reference/Cargo.toml
cp Cargo.lock target/reference/
python3 .github/check-cargo.py build --offline --manifest-path target/reference/Cargo.toml --release --target-dir target
cp target/release/rust-bench experimental/compare.py experimental/cloud_checks.py experimental/README.md LICENSE "$out/"
python3 "$out/compare.py" "$@" | tee "$out/results.json"
