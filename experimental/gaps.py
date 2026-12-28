"""Summarize the branch delta and the remaining port before opening a PR."""
import argparse
import collections
import platform
import subprocess
import sys

sys.dont_write_bytecode = True
from parity import PORTS, ROOT


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT).decode().strip("\0\n")


def paths(*args):
    return set(filter(None, git(*args).split("\0")))


def code(path):
    return "`" + path.replace("`", "'").replace("\n", " ") + "`"


def report(base):
    start = git("merge-base", base, "HEAD")
    delta = paths("diff", "--name-only", "--no-renames", "-z", start, "--")
    delta.update(paths("ls-files", "-z", "--others", "--exclude-standard"))
    files = paths("ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "crates")
    rust = {p for p in files if p.endswith(".rs") and (ROOT / p).is_file()}
    counts = collections.Counter(p.split("/")[1] for p in rust)
    mapped = {p for p in rust.intersection(PORTS) if (ROOT / "experimental/blood" / PORTS[p]).is_file()}
    changed = {p for p in delta if p.startswith("crates/")
               or p in {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "build.ps1"} or p.startswith(".cargo/")}
    print("## EmuPilot Blood gap analysis\n")
    print(f"Compared working tree at {code(git('rev-parse', '--short', 'HEAD'))} "
          f"against {code(base)} from {code(start[:12])}.\n")
    print(f"**{len(mapped)} of {len(rust)} Rust files have mapped comparisons. "
          f"{len(rust - mapped)} remain unmapped.** Counts include tests and do not measure feature parity.\n")
    print("### Impact of this change\n")
    print(f"Comparison host {code(platform.system() + ' ' + platform.machine())}.\n")
    release = sorted(p for p in delta if p.startswith((".github/workflows/", ".github/package-release")))
    if release:
        print("Release or CI changes require separate verification of artifact names, signing and updater isolation.")
        for path in release:
            print(f"- {code(path)}")
        print()
    if not changed:
        print("No Rust crate or Cargo inputs changed.")
    for path in sorted(changed):
        if path in PORTS:
            port = "experimental/blood/" + PORTS[path]
            note = "changed together" if port in delta else "Blood unchanged, review behavior"
            print(f"- {code(path)} paired with {code(port)} ({note})")
        elif path.endswith(".rs"):
            print(f"- {code(path)} has no Blood comparison. Port or document the gap.")
        else:
            print(f"- {code(path)} needs build or resource review.")
    print("\n### Compared behavior\n")
    for path, port in sorted(PORTS.items()):
        if path not in rust or not (ROOT / "experimental/blood" / port).is_file():
            print(f"- Missing source or port for {code(path)}. Repair the mapping.")
            continue
        changed_port = " (Blood changed)" if "experimental/blood/" + port in delta else ""
        print(f"- {code(path)} — {code(port)}{changed_port}")
    print("\n### Remaining gaps\n")
    print("| Crate | Mapped files | Unmapped files |\n|---|---:|---:|")
    for crate, count in sorted(counts.items()):
        paired = sum(p.split("/")[1] == crate for p in mapped)
        print(f"| {code(crate)} | {paired} | {count - paired} |")
    print("\nPartial mappings include configuration discovery, diskless and recommended disk creation in library, selected VM startup and filename checks in model, USB and display defaults in plan, standalone raw and QCOW2 imports, existing disk attachment, preallocation and disk operations in image, and serial QMP commands. "
          "The complete saved machine schema, booting installed guests, full launch plans, snapshots, compressed storage, display transport, guest tools, MCP, Spaces and complete native apps remain unverified. The macOS preview implements the Home layout, Machines search, tabs, file open, folder scan and saved configuration summaries. Automated checks cover pointer and keyboard events in a headless scene. Restart checks cover library and tab restoration, pane visibility, damaged preference recovery and opening a configuration argument. Native chooser and close handling still need live verification. The minimum-width Home view clips card text in both builds. Full menu, dialog, settings and machine page layout, interactive resizing, editing and launching remain unverified. "
          "The benchmark cannot replace the application.\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("base", nargs="?", default="origin/develop")
    report(parser.parse_args().base)
