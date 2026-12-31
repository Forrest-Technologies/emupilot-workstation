#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
tool=${1:?Blood tool directory required}
out=${2:?Output directory required}
export PYTHONWARNINGS=error
# Resolve the native UI against this exact compiler in a fresh workspace.
stage="$tool/workspace"
mkdir -p "$stage"/{blood,workstation}
cp experimental/blood/{agents,agent_files,appliance,delete,descriptor,ova,vmx,base64,binary,cache,catalog,clone,cloud,configuration,devices,discovery,distribution,export,files,forward,guest,hardware,home,host_env,import,keys,lan,launch,memory_map,model,monitor,nbd,networks,objects,options,ovf,packed,pci,processor,resources,rfb,runtime,seed,settings,setup,snapshot,seamless,tools,volume,writer}.blood "$stage/blood/"
sed "/entry:/d" experimental/blood/package.blood > "$stage/blood/package.blood"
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
