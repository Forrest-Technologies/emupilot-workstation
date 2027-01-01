"""Track reviewed Rust inputs separately from behavioral comparisons."""
import argparse
import hashlib
import json
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BASELINE = ROOT / "experimental/parity.json"
PORTS = {
    "crates/core/src/hardware/running/footprint.rs": "footprint.blood",
    "crates/core/src/hardware/memory.rs": "memory_map.blood",
    "crates/desktop/src/inspector.rs": "memory_map.blood",
    "crates/machine/src/agents.rs": "agents.blood",
    "crates/core/src/remote.rs": "files.blood",
    "crates/core/src/transfer.rs": "files.blood",
    "crates/core/src/setup.rs": "setup.blood",
    "crates/core/src/download.rs": "cache.blood",
    "crates/core/src/cloud.rs": "cloud.blood",
    "crates/core/src/ovf.rs": "ovf.blood",
    "crates/core/src/library.rs": "library.blood",
    "crates/machine/src/model.rs": "model.blood",
    "crates/machine/src/catalog.rs": "catalog.blood",
    "crates/machine/src/prefs.rs": "networks.blood",
    "crates/machine/src/lan.rs": "lan.blood",
    "crates/machine/src/plan.rs": "launch.blood",
    "crates/machine/src/iso.rs": "iso.blood",
    "crates/machine/src/guest.rs": "guest.blood",
    "crates/tools-proto/src/lib.rs": "guest.blood",
    "crates/tools-proto/src/copied.rs": "copied.blood",
    "crates/tools-proto/src/disk.rs": "disk_proto.blood",
    "crates/machine/src/display/clipboard.rs": "clipboard_proto.blood",
    "crates/machine/src/net.rs": "net_host.blood",
    "crates/core/src/forward.rs": "forward.blood",
    "crates/core/src/unix_host.rs": "runtime.blood",
    "crates/core/src/compress.rs": "writer.blood",
    "crates/core/src/resources.rs": "resources.blood",
    "crates/core/src/host.rs": "host_env.blood",
    "crates/core/src/hardware/gdb.rs": "hw_gdb.blood",
    "crates/core/src/hardware/packets.rs": "hw_gdb.blood",
    "crates/core/src/shares.rs": "shares.blood",
    "crates/core/src/update.rs": "update.blood",
    "crates/core/src/process.rs": "process.blood",
    "crates/core/src/unix_process.rs": "process.blood",
    "crates/machine/src/dbus.rs": "dbus_display.blood",
    "crates/machine/src/display/bus.rs": "dbus_display.blood",
    "crates/machine/src/display/mod.rs": "dbus_display.blood",
    "crates/machine/src/snapshot.rs": "snapshot.blood",
    "crates/machine/src/display/rfb.rs": "rfb.blood",
    "crates/machine/src/qmp.rs": "qmp.blood",
    "crates/machine/src/image.rs": "image.blood",
    "crates/machine/src/base64.rs": "base64.blood",
    "crates/machine/src/settings.rs": "settings.blood",
    "crates/machine/src/keys.rs": "keys.blood",
    "crates/workspace-ui/src/lib.rs": "home.blood",
}


def port_units(port):
    shared = {
        "footprint.blood": ["memory_map.blood"],
        "runtime.blood": ["host_env.blood", "resources.blood", "launch.blood", "snapshot.blood"],
        "writer.blood": ["export.blood", "snapshot.blood", "packed.blood", "nbd.blood"],
        "resources.blood": ["host_env.blood", "runtime.blood", "launch.blood", "lan.blood"],
        "agents.blood": ["model.blood"],
        "launch.blood": ["nbd.blood", "packed.blood", "export.blood", "runtime.blood", "guest.blood", "catalog.blood", "lan.blood", "networks.blood"],
        "networks.blood": ["model.blood", "launch.blood", "runtime.blood"],
        "lan.blood": ["launch.blood", "runtime.blood", "devices.blood"],
        "model.blood": ["options.blood", "hardware.blood"],
        "files.blood": ["agent_files.blood", "base64.blood", "guest.blood", "tools.blood", "launch.blood", "catalog.blood"],
        "guest.blood": ["agent_files.blood", "files.blood", "monitor.blood", "runtime.blood", "seamless.blood", "tools.blood"],
        "snapshot.blood": ["options.blood", "configuration.blood", "devices.blood", "runtime.blood", "monitor.blood", "launch.blood"],
        "rfb.blood": ["keys.blood"],
        "qmp.blood": ["processor.blood", "memory_map.blood", "objects.blood", "pci.blood", "keys.blood", "lan.blood", "hardware.blood", "options.blood", "snapshot.blood", "monitor.blood", "runtime.blood", "rfb.blood", "devices.blood"],
        "iso.blood": ["volume.blood"],
        "library.blood": ["writer.blood", "packed.blood", "nbd.blood", "discovery.blood", "configuration.blood", "clone.blood", "live_clone.blood", "delete.blood", "export.blood", "ovf.blood"],
        "ovf.blood": ["writer.blood", "nbd.blood", "packed.blood", "appliance.blood", "descriptor.blood", "ova.blood", "vmx.blood", "configuration.blood", "model.blood", "snapshot.blood", "export.blood", "hardware.blood", "catalog.blood", "launch.blood", "volume.blood"],
        "image.blood": ["writer.blood", "nbd.blood", "export.blood", "packed.blood", "configuration.blood", "import.blood"],
        "settings.blood": ["binary.blood"],
        "cloud.blood": ["configuration.blood", "writer.blood", "packed.blood", "distribution.blood", "cache.blood"],
        "setup.blood": ["seed.blood", "binary.blood", "configuration.blood"],
    }
    return [port, *shared.get(port, [])]


def inventory():
    paths = subprocess.check_output(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "crates", "experimental/blood", "experimental/workstation", "experimental/space", "experimental/tools", "experimental/android", "experimental/winapp", "Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".cargo", "build.ps1"],
        cwd=ROOT,
    ).decode().split("\0")
    groups = {}
    for name in sorted(filter(None, paths)):
        path = ROOT / name
        if not path.is_file():
            raise SystemExit(f"Missing tracked input {name}")
        group = name.split("/")[1] if name.startswith("crates/") else "workspace"
        if name.startswith("experimental/"):
            group = "experimental/" + name.split("/")[1]
        digest = groups.setdefault(group, hashlib.sha256())
        digest.update(name.encode() + b"\0" + hashlib.sha256(path.read_bytes()).digest())
    paired = {}
    for source, port in PORTS.items():
        units = port_units(port)
        paired[source] = {
            "rust": hashlib.sha256((ROOT / source).read_bytes()).hexdigest(),
            "blood": hashlib.sha256(b"".join((ROOT / "experimental/blood" / unit).read_bytes() for unit in units)).hexdigest(),
        }
    return {"reviewed_inputs": {k: h.hexdigest() for k, h in groups.items()}, "comparisons": paired}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--record", action="store_true", help="record reviewed inputs after comparing both builds")
    args = parser.parse_args()
    current = inventory()
    if args.record:
        BASELINE.write_text(json.dumps(current, indent=2, sort_keys=True) + "\n")
        return
    previous = json.loads(BASELINE.read_text())
    for section, entries in current.items():
        old = previous.get(section, {})
        for name in sorted(old.keys() | entries.keys()):
            if old.get(name) != entries.get(name):
                print(f"Review {section}: {name}")
    if previous != current:
        raise SystemExit("Experimental inputs changed. Follow experimental/README.md before recording.")


if __name__ == "__main__":
    main()
