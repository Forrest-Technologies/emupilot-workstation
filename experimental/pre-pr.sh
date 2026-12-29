#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target/experimental
report=target/experimental/GAPS.md
python3 experimental/gaps.py "${1:-origin/develop}" | tee "$report"
outcome=0
if python3 experimental/parity.py; then
    echo 'Reviewed input manifest matches.' | tee -a "$report"
else
    echo 'Input drift needs review. See the changed paths above.' | tee -a "$report"
    outcome=1
fi
if [[ $# -gt 0 ]]; then shift; fi
if bash experimental/build.sh "$@"; then
    echo "Blood check, lint, release tests and build passed with zero diagnostics." | tee -a "$report"
    head -n 3 target/experimental/toolchains.txt | tee -a "$report"
    python3 - <<'PYTHON' | tee -a "$report"
import json
from pathlib import Path
results = json.loads(Path("target/experimental/results.json").read_text())
print(f"Passed on this host for {results['guest_profiles']} guest profiles, diskless configuration creation and Rust loading, library discovery, media detection, hardware defaults, VM names, filenames, MAC validation, VM startup checks, "
      "ISO and Joliet files, Base64, keyboard input, firmware settings and home data.")
for case in ["vm-arm64", "vm-x64", "vm-arm64-reports", "vm-x64-reports", "saved-windows-xp", "saved-alpine-x64", "saved-alpine-arm64", "arm64-auto", "arm64-emulated", "arm64-hardware", "devices", "offline-devices", "inspector-monitor", "network", "disk", "create-disks", "draft", "packed", "packed-launch", "cloud-install", "cloud-packed", "storage", "import", "import-packed", "export", "disk-conversion", "store-changes", "clone", "delete-machine", "snapshot", "power-off-policy", "snapshot-memory", "suspend-resume", "auto-protect", "packed-live-merge", "snapshot-live-delete", "snapshot-live-clone"]:
    status = "passed" if case in results["live_qemu"] else "skipped, required tools, firmware or platform unavailable"
    print(f"- {case} {status}")
print("Guest address ranking, fragmented QEMU agent network replies and local machine and folder decisions matched Rust.")
print("Tools power frames and guest-agent requests matched Rust. Rejection, malformed reply and timeout cases passed.")
print("File names and paths matched Rust. Nine simulated Tools sessions passed and Rust accepted the message transcripts.")
print("Guest file routing and Desktop lookup matched Rust. Eight simulated QEMU guest-agent file sessions passed.")
print("Tools greeting, resolution, clipboard payload and restart matched Rust. Clock sync, fragmented frames and simultaneous transfers passed.")
print("Ordered TCG plans matched for diskless profiles. Monitor transports and initial pause were checked separately.")
print("Diskless hardware plans matched for " + " and ".join(results["hardware_plans"]) +
      ". This checks arguments only. Host audio selection and per-binary caching matched Rust with simulated QEMU drivers.")
if "create-disks" in results["live_qemu"]:
    print("Ordered TCG plans also matched for profiles with disks and setup media.")
if "preallocation" in results["live_qemu"]:
    print("- Full disk preallocation verified on this host.")
elif "preallocation-unsupported" in results["live_qemu"]:
    print("- QEMU rejects falloc here. Both implementations reported it and removed incomplete disks.")
PYTHON
    if [[ $(uname -s) == Darwin && -z ${CI:-} ]]; then
        if python3 -W error experimental/check-window.py; then
            echo 'Local MCP tool descriptions, inventory and settings validation, filtering, cancellation and resource checks, packed disk server, Home and Create geometry, private pasteboard conversion, library render and restart checks passed.' | tee -a "$report"
        else
            echo 'Workstation checks failed. Inspect the first error for the affected MCP, disk or window case.' | tee -a "$report"
            outcome=1
        fi
    elif [[ $(uname -s) == Linux && ${EMUPILOT_CHECK_LINUX_WINDOW:-0} == 1 ]]; then
        if bash experimental/check-linux-window.sh; then
            echo 'Linux packed disk server, Vulkan Home and Create geometry, library and restart checks passed.' | tee -a "$report"
        else
            echo 'Linux Vulkan workstation check failed.' | tee -a "$report"
            outcome=1
        fi
    else
        echo 'Native workspace rendering and geometry skipped on this host.' | tee -a "$report"
    fi
else
    echo 'Build or comparison failed. No passing result for this run.' | tee -a "$report"
    outcome=1
fi
exit "$outcome"
