"""Summarize the branch delta and the remaining port before opening a PR."""
import argparse
import collections
import html
import platform
import subprocess
import sys

sys.dont_write_bytecode = True
from parity import PORTS, ROOT, port_units


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT).decode().strip("\0\n")


def paths(*args):
    return set(filter(None, git(*args).split("\0")))


def code(path):
    return "`" + path.replace("`", "'").replace("\n", " ") + "`"


# These checks cover specific behavior only. Keep them outside PORTS so
# changes still flag unmapped files and never increase the mapping count.
PARTIAL_CHECKS = {
    "crates/desktop/src/agents.rs": ("private workstation socket, one-time permission prompt and inventory", "experimental/workstation/bridge.blood"),
    "crates/mcp/src/protocol.rs": ("MCP initialization, listing, permission and error cases", "experimental/workstation/protocol.blood"),
    "crates/mcp/src/tools/machines.rs": ("inventory, settings, log selection, Tools guest metadata and guest agent readiness", "experimental/check-window.py"),
    "crates/mcp/src/relay.rs": ("duplex stdio cancellation and end-of-input handling", "experimental/workstation/bridge.blood"),
    "crates/mcp/src/image.rs": ("QEMU capture, screen sizing, channel order and area averaging", "experimental/workstation/picture.blood"),
    "crates/mcp/src/tools/resources.rs": ("VM summary, templates, log tail, offline screen error and disabled access", "experimental/check-window.py"),
    "crates/desktop/src/seamless.rs": ("Tools window protocol, clipping and scaled guest input", "experimental/workstation/mirrors.blood"),
    "crates/core/src/compress.rs": ("local and external disk conversion, shared source checks, folding and recovery", "experimental/blood/writer.blood"),
    "crates/machine/src/packed/nbd.rs": ("read-only NBD data and allocation queries", "experimental/blood/nbd.blood"),
    "crates/machine/src/packed/server.rs": ("packed overlay conversion and private socket lifecycle", "experimental/blood/export.blood"),
    "crates/machine/src/packed/mod.rs": ("two-slot headers, sparse indexes and Brotli blocks", "experimental/blood/packed.blood"),
    "crates/desktop/src/inspector.rs": ("PCI, memory and property formatting", "experimental/compare.py"),
    "crates/desktop/src/machine.rs": ("device rows, inspector monitor actions, cloning and deletion", "experimental/workstation/main.blood"),
    "crates/core/src/hardware/cpu.rs": ("register counts and segmented PC and SP", "experimental/blood/processor.blood"),
    "crates/core/src/hardware/memory.rs": ("flat memory map parsing", "experimental/blood/memory_map.blood"),
    "crates/core/src/hardware/mod.rs": ("monitor reports and PCI bridge traversal", "experimental/blood/pci.blood"),
    "crates/core/src/unix_host.rs": ("automatic TCG and explicit hardware selection", "experimental/blood/runtime.blood"),
    "crates/machine/src/host.rs": ("Unix audio driver selection and caching", "experimental/blood/runtime.blood"),
    "crates/core/src/vm.rs": ("offline drive and network edits, AutoProtect, guest port open state and background address polling", "experimental/blood/devices.blood"),
    "crates/desktop/src/tests.rs": ("Home and Create geometry", "experimental/check-window.py"),
    "crates/desktop/src/clipboard.rs": ("two translucent RGBA pixels", "experimental/check-window.py"),
    "crates/desktop/src/main.rs": ("Inspector shortcut, Seamless/Console switching and AutoProtect schedule wiring", "experimental/workstation/main.blood"),
    "crates/desktop/src/workspace.rs": ("File menu Export, View menu Console View and workspace persistence", "experimental/workstation/workspace.blood"),
    "crates/mcp/src/http.rs": ("Streamable HTTP origin, auth, chunked body and header-consistency checks", "experimental/workstation/mcp_http.blood"),
    "crates/mcp/src/devicetree.rs": ("flattened device tree node listing and filtering", "experimental/workstation/mcp_devicetree.blood"),
    "crates/mcp/src/tools/state.rs": ("tool catalog, argument validation and permission classification", "experimental/workstation/mcp_tools.blood"),
    "crates/mcp/src/tools/screen.rs": ("computer/read_screen/act_on/windows/wait_for argument validation", "experimental/workstation/mcp_tools.blood"),
    "crates/mcp/src/tools/seat.rs": ("clipboard and seat input tool validation", "experimental/workstation/mcp_tools.blood"),
    "crates/mcp/src/tools/guest.rs": ("run_command/background_command/read_file/write_file/list_files/copy_files validation", "experimental/workstation/mcp_tools.blood"),
    "crates/mcp/src/tools/hardware.rs": ("processor/memory/devices/firmware/trace argument validation", "experimental/workstation/mcp_tools.blood"),
    "crates/mcp/src/tools/mod.rs": ("17-tool registry and JSON-RPC input normalization", "experimental/workstation/mcp_tools.blood"),
    "crates/mcp/src/tools/atlas.rs": ("explore/adjust/teach schemas, validation and live routing", "experimental/workstation/mcp_analysis.blood"),
    "crates/mcp/src/tools/extract.rs": ("extract schema, validation and live hardware permission routing", "experimental/workstation/mcp_analysis.blood"),
    "crates/mcp/src/tools/sources.rs": ("source name validation and HTML safety checks", "experimental/workstation/mcp_analysis.blood"),
    "crates/core/src/hardware/paging.rs": ("x86-64 and ARM64 page table walking and translation", "experimental/blood/hw_paging.blood"),
    "crates/core/src/hardware/firmware.rs": ("ACPI tables, checksums, XSDT, SMBIOS and UEFI variable readers", "experimental/blood/hw_paging.blood"),
    "crates/core/src/hardware/probe.rs": ("QTest probe framing, memory/port/IRQ commands and reply parsing", "experimental/blood/hw_paging.blood"),
    "crates/core/src/hardware/trace.rs": ("trace event parsing and event/packet capture planning", "experimental/blood/hw_trace.blood"),
    "crates/core/src/hardware/tap.rs": ("tap line framing", "experimental/blood/hw_trace.blood"),
    "crates/core/src/hardware/code.rs": ("x86 code width, ARM64 instruction decoding and formatting", "experimental/blood/hw_trace.blood"),
    "crates/core/src/hardware/atlas/mod.rs": ("atlas model orchestration and typed memory walks", "experimental/blood/hw_atlas.blood"),
    "crates/core/src/hardware/atlas/bits.rs": ("bitfield extraction and masked edit planning", "experimental/blood/hw_atlas.blood"),
    "crates/core/src/hardware/atlas/journal.rs": ("atlas edit merging, replay and undo tracking", "experimental/blood/hw_atlas.blood"),
    "crates/core/src/hardware/atlas/names.rs": ("symbol table parsing, ELF section/symbol lookup and address resolution", "experimental/blood/hw_atlas.blood"),
    "crates/core/src/hardware/atlas/pages.rs": ("mapped page-range enumeration", "experimental/blood/hw_atlas.blood"),
    "crates/core/src/hardware/atlas/places.rs": ("atlas byte-window slicing", "experimental/blood/hw_atlas.blood"),
    "crates/core/src/hardware/atlas/shapes.rs": ("BTF type decoding", "experimental/blood/hw_atlas.blood"),
    "crates/core/src/hardware/atlas/walk.rs": ("dot-path member and array-index pointer walking", "experimental/blood/hw_atlas.blood"),
    "crates/core/src/hardware/extract/mod.rs": ("binary/image extraction orchestration and formatting", "experimental/blood/hw_extract.blood"),
    "crates/core/src/hardware/extract/calls.rs": ("x86/x64 call target scanning", "experimental/blood/hw_extract.blood"),
    "crates/core/src/hardware/extract/dos.rs": ("DOS MZ and extended image extraction", "experimental/blood/hw_extract.blood"),
    "crates/core/src/hardware/extract/forms.rs": ("raw/hex/C/Rust/Python/Base64/strings output formatting", "experimental/blood/hw_extract.blood"),
    "crates/core/src/hardware/extract/fresh.rs": ("changed 64-byte page-line tracking", "experimental/blood/hw_extract.blood"),
    "crates/core/src/hardware/extract/imports.rs": ("PE import table parsing", "experimental/blood/hw_extract.blood"),
    "crates/core/src/hardware/extract/macho.rs": ("Mach-O binary header and section parsing", "experimental/blood/hw_extract.blood"),
    "crates/core/src/hardware/extract/programs.rs": ("image rebuild and symbol extraction", "experimental/blood/hw_extract.blood"),
    "crates/core/src/hardware/extract/source.rs": ("guest memory span capture", "experimental/blood/hw_extract.blood"),
    "crates/core/src/hardware/extract/streams.rs": ("embedded stream unpacking", "experimental/blood/hw_extract.blood"),
    "crates/core/src/hardware/extract/things.rs": ("artifact detection", "experimental/blood/hw_extract.blood"),
    "crates/core/src/hardware/running/mod.rs": ("live guest OS process inspection", "experimental/blood/hw_running.blood"),
    "crates/core/src/hardware/running/dos.rs": ("DOS MCB/PSP process listing", "experimental/blood/hw_running.blood"),
    "crates/core/src/hardware/running/extender.rs": ("protected-mode segment descriptor parsing", "experimental/blood/hw_running.blood"),
    "crates/core/src/hardware/running/files.rs": ("file-backed page enumeration", "experimental/blood/hw_running.blood"),
    "crates/core/src/hardware/running/layout.rs": ("NT EPROCESS layout discovery", "experimental/blood/hw_running.blood"),
    "crates/core/src/hardware/running/linux.rs": ("Linux task_struct list walking", "experimental/blood/hw_running.blood"),
    "crates/core/src/hardware/running/nt.rs": ("Windows NT process list walking", "experimental/blood/hw_running.blood"),
    "crates/core/src/hardware/running/spaces.rs": ("guest page-table root discovery", "experimental/blood/hw_running.blood"),
    "crates/core/src/hardware/running/temple.rs": ("TempleOS task walking", "experimental/blood/hw_running.blood"),
    "crates/core/src/hardware/running/unpack.rs": ("staged image origin resolution", "experimental/blood/hw_running.blood"),
    "crates/machine/src/packed/sink.rs": ("synchronous packed .brimg block sink", "experimental/blood/packed_writer.blood"),
    "crates/machine/src/packed/writer.rs": ("packed .brimg compaction and header serialization", "experimental/blood/packed_writer.blood"),
    "crates/winkit/src/clipboard.rs": ("Windows clipboard CRLF normalization, drop-list UTF-16 and fingerprinting", "experimental/winapp/winkit.blood"),
    "crates/winkit/src/image.rs": ("BGRA/DIB image conversion and PNG signature/limit checks", "experimental/winapp/winkit.blood"),
    "crates/winkit/src/promise.rs": ("FILEDESCRIPTORW promised-file descriptors and stream state", "experimental/winapp/winkit.blood"),
    "crates/winkit/src/lib.rs": ("winkit clipboard/image/promise exports", "experimental/winapp/winkit.blood"),
    "crates/app/src/theme.rs": ("Windows 14-color palette, DPI scaling and layout metrics", "experimental/winapp/theme.blood"),
    "crates/app/src/keyboard.rs": ("Win32 virtual-key/scancode translation and Ctrl+Alt capture state", "experimental/winapp/keyboard.blood"),
    "crates/app/src/pace.rs": ("DwmFlush frame pacing and agent timing rules", "experimental/winapp/pace.blood"),
    "crates/app/src/inspector/hex.rs": ("hex display/glow, staged edits, selection and undo", "experimental/winapp/inspector.blood"),
    "crates/app/src/launch.rs": ("background launch command and flag formatting", "experimental/winapp/main.blood"),
    "crates/app/src/note.rs": ("agent note sizing and 60-column path wrapping", "experimental/winapp/theme.blood"),
    "crates/app/src/menus.rs": ("Windows menu hierarchy, 65 command IDs, enablement table and host disc drives", "experimental/winapp/menus.blood"),
    "crates/app/src/form.rs": ("dialog-unit geometry, template word stream, validation and dark skin rules", "experimental/winapp/form.blood"),
    "crates/app/src/bar.rs": ("fullscreen top-bar slide state machine, DPI layout and linger/hide timers", "experimental/winapp/bar.blood"),
    "crates/app/src/console.rs": ("guest console stretch/view math, cursor mapping, wheel notches and capture rules", "experimental/winapp/console.blood"),
    "crates/app/src/updates.rs": ("Windows update cadence, trial supervisor and update dialogs", "experimental/winapp/updates.blood"),
    "crates/app/src/agents.rs": ("Windows agent permissions, path containment, take-over, prompt state and log rollover", "experimental/winapp/agents.blood"),
    "crates/app/src/dialogs/mod.rs": ("Windows shared dialog models, validation and field formatting", "experimental/winapp/dialogs.blood"),
    "crates/app/src/dialogs/about.rs": ("Windows About dialog metadata and version formatting", "experimental/winapp/dialogs.blood"),
    "crates/app/src/dialogs/agents.rs": ("Windows Agent permissions dialog state and rules", "experimental/winapp/dialogs.blood"),
    "crates/app/src/dialogs/preferences.rs": ("Windows Preferences dialog fields and validation", "experimental/winapp/dialogs.blood"),
    "crates/app/src/dialogs/networks.rs": ("Windows virtual networks dialog CIDR/subnet validation", "experimental/winapp/dialogs.blood"),
    "crates/app/src/dialogs/download.rs": ("Windows driver/image download dialog progress and error states", "experimental/winapp/dialogs.blood"),
    "crates/app/src/dialogs/transfer.rs": ("Windows file transfer dialog state and progress formatting", "experimental/winapp/dialogs.blood"),
    "crates/app/src/dialogs/new_vm.rs": ("Windows New VM wizard profile selection and validation", "experimental/winapp/dialogs_vm.blood"),
    "crates/app/src/dialogs/settings.rs": ("Windows VM Settings dialog hardware/storage/options state", "experimental/winapp/dialogs_vm.blood"),
    "crates/app/src/dialogs/snapshots.rs": ("Windows Snapshots & AutoProtect dialog state", "experimental/winapp/dialogs_vm.blood"),
    "crates/app/src/dialogs/clone.rs": ("Windows Clone VM dialog validation and path planning", "experimental/winapp/dialogs_vm.blood"),
    "crates/app/src/dialogs/import.rs": ("Windows Import VM dialog review and firmware validation", "experimental/winapp/dialogs_vm.blood"),
    "crates/app/src/inspector.rs": ("Windows Inspector pages, spots, address/pattern parsing and register views", "experimental/winapp/inspector_views.blood"),
    "crates/app/src/inspector/explore.rs": ("Windows Inspector memory/PCI explorer state and filtering", "experimental/winapp/inspector_views.blood"),
    "crates/app/src/inspector/extract.rs": ("Windows Inspector extract sheets and form state", "experimental/winapp/inspector_views.blood"),
    "crates/app/src/inspector/programs.rs": ("Windows Inspector running programs view state", "experimental/winapp/inspector_views.blood"),
    "crates/app/src/inspector/paint.rs": ("Windows Inspector paint formatting and layout math", "experimental/winapp/inspector_views.blood"),
    "crates/app/src/inspector/paint/explore.rs": ("Windows Inspector explorer paint layout", "experimental/winapp/inspector_views.blood"),
    "crates/app/src/inspector/paint/extract.rs": ("Windows Inspector extract paint layout", "experimental/winapp/inspector_views.blood"),
    "crates/app/src/inspector/paint/programs.rs": ("Windows Inspector programs paint layout", "experimental/winapp/inspector_views.blood"),
    "crates/app/src/seamless.rs": ("Windows Seamless guest window mirroring, restacking and input mapping", "experimental/winapp/seamless.blood"),
    "crates/app/src/unity.rs": ("Windows Unity launcher and clipboard mirror decisions", "experimental/winapp/seamless.blood"),
    "crates/app/src/tray.rs": ("Windows system tray menu and activation logic", "experimental/winapp/seamless.blood"),
    "crates/app/src/app.rs": ("Windows main workstation app state machine and tab management", "experimental/winapp/runtime.blood"),
    "crates/app/src/shell.rs": ("Windows shell workspace layout and navigation state", "experimental/winapp/runtime.blood"),
    "crates/app/src/surface.rs": ("Windows surface hit-testing and coordinate transforms", "experimental/winapp/runtime.blood"),
    "crates/app/src/gfx.rs": ("Windows graphics geometry and color helpers", "experimental/winapp/runtime.blood"),
    "crates/app/src/icons.rs": ("Windows vector icon artwork and SVG path parsing", "experimental/winapp/runtime.blood"),
    "crates/app/src/win.rs": ("Windows wide-text encoding and ask-dialog geometry helpers", "experimental/winapp/runtime.blood"),
    "crates/android/src/keys.rs": ("Android keycode to RFB/PS2 scancode and terminal escape translation", "experimental/android/keys.blood"),
    "crates/android/src/model.rs": ("Android machine catalog, image sniffing, config/library validation and display fitting", "experimental/android/model.blood"),
    "crates/android/src/rights.rs": ("Android adb/Shizuku/root/phantom permission checks and work plans", "experimental/android/rights.blood"),
    "crates/android/src/signs.rs": ("Android frame/block/braille/arrow rasterizer and Canvas", "experimental/android/signs.blood"),
    "crates/android/src/windows.rs": ("Android X11 window manager state machine, panes and stretch layout math", "experimental/android/windows.blood"),
    "crates/android/src/terminal.rs": ("Android VT100/ANSI terminal emulator, SGR, DEC graphics, OSC, selection and reflow", "experimental/android/terminal.blood"),
    "crates/android/src/agents.rs": ("Android agent doorway planning, permissions and risky-touch rules", "experimental/android/agents.blood"),
    "crates/android/src/agents/spaces.rs": ("Android space agent path routing, command words and screen/job formatting", "experimental/android/agents.blood"),
    "crates/android/src/agents/desktops.rs": ("Android desktop agent room clamping, window lookup and log tailing", "experimental/android/agents.blood"),
    "crates/android/src/agents/phone.rs": ("Android phone agent 18-key table, typing rules, volume math and app matching", "experimental/android/agents.blood"),
    "crates/android/src/agents/screen.rs": ("Android screen scale fitting, XML/JSONL node parsing and text description", "experimental/android/agents.blood"),
    "crates/android/src/inspect.rs": ("Android Inspector records, address/byte formatting and findings", "experimental/android/inspect_watch.blood"),
    "crates/android/src/watch.rs": ("Android permission watch state machine, grants, redaction and audit log", "experimental/android/inspect_watch.blood"),
    "crates/android/src/host.rs": ("Android host package ROMs/firmware copy plans, boot edits and memory checks", "experimental/android/host_device.blood"),
    "crates/android/src/device.rs": ("Android device insets, keyboard letter/third-level mapping and device facts", "experimental/android/host_device.blood"),
    "crates/android/src/app.rs": ("Android main App state machine, sheets, settings and phone layout math", "experimental/android/app.blood"),
    "crates/android/src/app/desktops.rs": ("Android app desktop tabs and display management", "experimental/android/app.blood"),
    "crates/android/src/app/inspecting.rs": ("Android app inspector pages, probes and register diffs", "experimental/android/app.blood"),
    "crates/android/src/app/spaces.rs": ("Android app space lifecycle, tabs and shell coordination", "experimental/android/app.blood"),
    "crates/android/src/app/watching.rs": ("Android app agent oversight, prompts and toast notifications", "experimental/android/app.blood"),
    "crates/android/src/canvas.rs": ("Android Canvas Rect/Align/Surface drawing and text layout", "experimental/android/ui_runtime.blood"),
    "crates/android/src/console.rs": ("Android Console zoom, placement, gestures, terminal drag/scroll and key routing", "experimental/android/ui_runtime.blood"),
    "crates/android/src/desktop.rs": ("Android Desktop clipboard offers and window patience state", "experimental/android/ui_runtime.blood"),
    "crates/android/src/shell.rs": ("Android Shell/Job/Shells session state machine", "experimental/android/ui_runtime.blood"),
    "crates/android/src/java.rs": ("Android JNI call and method signature contract tables", "experimental/android/ui_runtime.blood"),
    "crates/desktop/src/closing.rs": ("tab/app close-guard policy and running-VM confirmation dialog", "experimental/workstation/closing.blood"),
    "crates/desktop/src/console.rs": ("guest console display/input state and stretch/fit modes", "experimental/workstation/console.blood"),
    "crates/desktop/src/icons.rs": ("fixed vector toolbar icon geometry", "experimental/workstation/icons.blood"),
    "crates/desktop/src/import.rs": ("appliance import review and validation", "experimental/workstation/appliance.blood"),
    "crates/desktop/src/updates.rs": ("desktop update trial confirmation, rollback and check messages", "experimental/workstation/updates.blood"),
    "crates/mcp/src/transport.rs": ("line-delimited JSON-RPC transport framing, concurrency limits and parse errors", "experimental/workstation/mcp_transport.blood"),
    "crates/space/src/elf.rs": ("ELF64 program header and script parser", "experimental/space/elf.blood"),
    "crates/space/src/tree.rs": ("guest path normalization and deepest mount lookup", "experimental/space/tree.blood"),
    "crates/space/src/users.rs": ("Linux root/non-root UID/GID transitions", "experimental/space/users.blood"),
    "crates/space/src/filter.rs": ("seccomp BPF filter builder and simulator", "experimental/space/filter.blood"),
    "crates/space/src/images.rs": ("space image reference parser, Bearer auth challenge and archive magic detection", "experimental/space/images.blood"),
    "crates/space/src/pace.rs": ("CPU pacing, affinity bitsets and duty-cycle scheduler", "experimental/space/pace.blood"),
    "crates/space/src/power.rs": ("framed power protocol, HMAC-SHA256 sealing and proof verification", "experimental/space/power.blood"),
    "crates/space/src/calls.rs": ("Linux syscall classification and translation", "experimental/space/calls.blood"),
    "crates/space/src/unpack.rs": ("safe tar/archive path and whiteout unpacking rules", "experimental/space/unpack.blood"),
    "crates/space/src/load.rs": ("ELF auxiliary vector, stack and segment layout planning", "experimental/space/load.blood"),
    "crates/space/src/trace.rs": ("seccomp/ptrace event decoding and path rewriting", "experimental/space/trace.blood"),
    "crates/space/src/space.rs": ("Space configuration, environment and lifecycle state", "experimental/space/space.blood"),
    "crates/space/src/desktop.rs": ("X11 display commands, .desktop entry unescaping and Chromium --no-sandbox rules", "experimental/space/desktop.blood"),
    "crates/space/src/phone.rs": ("on phone MCP CLI tool matching, help detection and boolean parsing", "experimental/space/phone.blood"),
    "crates/space/src/pty.rs": ("terminal size, helper argv construction and killed exit status rules", "experimental/space/pty.blood"),
    "crates/space/src/sys.rs": ("Linux/Android sys constants, pointer untagging, room headroom and xattr owner parsing", "experimental/space/sys.blood"),
    "crates/tools/src/session.rs": ("Tools Outbox queue logic", "experimental/tools/session.blood"),
    "crates/tools/src/drive.rs": ("shared-drive address recognition", "experimental/tools/drive.blood"),
    "crates/tools/src/remote.rs": ("command-line splitting", "experimental/tools/remote.blood"),
    "crates/tools/src/files.rs": ("dropped host-to-guest file transfer state machine and unique naming", "experimental/tools/files.blood"),
    "crates/tools/src/paste.rs": ("promised clipboard file fetch queue and chunk clamping", "experimental/tools/paste.blood"),
    "crates/tools/src/apps.rs": ("guest Start menu shortcut filtering, deduplication and packaged app identity", "experimental/tools/apps.blood"),
    "crates/tools/src/controls.rs": ("UI Automation control roles, container filtering, visibility and text shortening", "experimental/tools/controls.blood"),
    "crates/tools/src/dav.rs": ("WebDAV method parsing, XML escaping and HTTP status lines", "experimental/tools/dav.blood"),
    "crates/tools/src/display.rs": ("guest display resolution clamping, alignment and mode validation", "experimental/tools/display.blood"),
    "crates/tools/src/machine.rs": ("guest OS version label formatting and IP address filtering", "experimental/tools/machine.blood"),
    "crates/tools/src/port.rs": ("virtio-serial frame bounds and reconnect backoff rules", "experimental/tools/port.blood"),
    "crates/tools/src/service.rs": ("Windows service lifecycle state transitions and session helper policy", "experimental/tools/service.blood"),
    "crates/tools/src/setup.rs": ("Guest Tools installer/uninstaller CLI mode parsing", "experimental/tools/setup.blood"),
    "crates/tools/src/tracker.rs": ("guest window tracker visibility, cloaked/tool-window skip rules and rect checks", "experimental/tools/tracker.blood"),
}


def unmapped(path):
    message = "no mapped Blood comparison"
    if path in PARTIAL_CHECKS:
        behavior, check = PARTIAL_CHECKS[path]
        if (ROOT / check).is_file():
            return f"{message}. Recheck {behavior} in {code(check)} and review the remaining behavior."
    return message + ". Port or document the gap."


def target_changes(start, tip, delta):
    if start == tip:
        print("The working branch includes the target tip.\n")
        return
    upstream = paths("diff", "--name-only", "--no-renames", "-z", start, tip, "--")
    commits = git("rev-list", "--count", "HEAD.." + tip)
    print(f"**The target has {commits} commits outside this branch.** "
          "Local comparisons exercise the working tree. Recheck against the target before opening a PR.\n")
    for path in sorted(upstream):
        if path in delta:
            impact = "also changed on this branch, compare both versions"
        elif path in PORTS:
            impact = "rerun comparisons for " + ", ".join(map(code, port_units(PORTS[path])))
        elif path.startswith("crates/") and path.endswith(".rs"):
            impact = unmapped(path)
        elif path.startswith(("experimental/", ".github/", ".cargo/", "crates/")) or path in {
            "Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "build.ps1"
        }:
            impact = "review build, benchmark or resource changes"
        else:
            continue
        print(f"- Target change {code(path)} — {impact}")
    print()


def gap_inventory(rust, mapped):
    remaining = rust - mapped
    partial = {path for path in remaining if path in PARTIAL_CHECKS
               and (ROOT / PARTIAL_CHECKS[path][1]).is_file()}
    missing = remaining - partial
    print(f"Of the {len(remaining)} unmapped files, {len(partial)} have a documented partial check "
          f"and {len(missing)} have no recorded comparison. A partial check never increases the mapped count.\n")
    print("| Crate | Mapped | Partial only | No recorded comparison | Total unmapped |")
    print("|---|---:|---:|---:|---:|")
    groups = collections.defaultdict(set)
    for path in rust:
        groups[path.split("/")[1]].add(path)
    for crate, files in sorted(groups.items()):
        print(f"| {code(crate)} | {len(files & mapped)} | {len(files & partial)} | "
              f"{len(files & missing)} | {len(files - mapped)} |")
    for crate, files in sorted(groups.items()):
        if not files - mapped:
            continue
        print(f"\n<details><summary>{html.escape(crate)} — {len(files - mapped)} unmapped</summary>\n")
        for path in sorted(files & partial):
            behavior, check = PARTIAL_CHECKS[path]
            print(f"- {code(path)} — only {behavior}. Recheck {code(check)}.")
        if files & missing:
            print("\nNo recorded comparison for these files\n")
            for path in sorted(files & missing):
                print(f"- {code(path)}")
        print("\n</details>")


def report(base):
    tip = git("rev-parse", "--verify", base + "^{commit}")
    start = git("merge-base", tip, "HEAD")
    delta = paths("diff", "--name-only", "--no-renames", "-z", start, "--")
    delta.update(paths("ls-files", "-z", "--others", "--exclude-standard"))
    files = paths("ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "crates")
    rust = {p for p in files if p.endswith(".rs") and (ROOT / p).is_file()}
    mapped = {p for p in rust.intersection(PORTS) if all(
        (ROOT / "experimental/blood" / unit).is_file() for unit in port_units(PORTS[p])
    )}
    changed = {p for p in delta if p.startswith("crates/")
               or p in {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "build.ps1"} or p.startswith(".cargo/")}
    print("## EmuPilot Blood gap analysis\n")
    print(f"Compared working tree at {code(git('rev-parse', '--short', 'HEAD'))} "
          f"against {code(base)} at {code(tip[:12])}, with merge base {code(start[:12])}.\n")
    print(f"**{len(mapped)} of {len(rust)} Rust files have mapped comparisons. "
          f"{len(rust - mapped)} remain unmapped.** Counts include tests and do not measure feature parity.\n")
    print("### Impact of this change\n")
    print(f"Comparison host {code(platform.system() + ' ' + platform.machine())}.\n")
    target_changes(start, tip, delta)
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
            ports = ["experimental/blood/" + unit for unit in port_units(PORTS[path])]
            note = "changed together" if delta.intersection(ports) else "Blood unchanged, review behavior"
            print(f"- {code(path)} paired with {', '.join(map(code, ports))} ({note})")
        elif path.endswith(".rs"):
            print(f"- {code(path)} has {unmapped(path)}")
        else:
            print(f"- {code(path)} needs build or resource review.")
    print("\n### Compared behavior\n")
    for path, port in sorted(PORTS.items()):
        units = port_units(port)
        if path not in rust or any(not (ROOT / "experimental/blood" / unit).is_file() for unit in units):
            print(f"- Missing source or port for {code(path)}. Repair the mapping.")
            continue
        changed_port = " (Blood changed)" if any("experimental/blood/" + unit in delta for unit in units) else ""
        print(f"- {code(path)} — {', '.join(map(code, units))}{changed_port}")
    print("\n### Remaining gaps\n")
    gap_inventory(rust, mapped)
    print("""
### What the comparisons establish

These are the checks available and observations from earlier isolated runs.
Use the run results below to see which checks passed on this host.

| Area | Evidence | Remaining work |
|---|---|---|
| Guest files | Rust path, name and collision comparisons. Rust decodes the simulated Tools conversations. Non-Windows fallback and Desktop lookup compared with Rust. Separate isolated Alpine runs returned matching 524,544-byte files through a Tools fixture and the real QEMU guest agent. | Test Windows Tools, interactive native dialogs and other guest distributions. Implement recursive copies. Guest handle release is best effort on connection loss. |
| Seamless | Rust and Blood exchange the same window control and launcher frames. Headless Blood tests cover clipped pixels, scaled pointer coordinates, key release and stale actions. | Compare native focus, stacking, popup windows, reconnects, clipboard capture, large overlapping windows, menu sizing and performance with real guests. |
| Guest integration | Guest agent network interface replies compared with Rust, including malformed entries and fragmented messages. Tools greeting, clock, power, resolution and bidirectional text and PNG frames. Tests cover guest focus, disabled sharing, invalid UTF-8 and backpressure. An instrumented workstation sent synthetic text to a simulated Tools peer and Ctrl+V to a disposable guest. A private Mac pasteboard checks both RGBA pixels from the Rust fixture, grant and cancellation. An Alpine fixture verified a private PNG digest. An Alpine guest running the QEMU agent rebooted and powered off. A disposable ARM64 guest with HVF answered a network interface query and then shut down. The TCG run did not reach the agent within two minutes. | Real guest application paste, large image performance, native focus changes, guest login and complete service integration. Tools replies can wait behind image conversion while captured. |
| Networking | Compared subnet validation, DHCP limits, custom networks and saved NAT, host-only, bridged TAP and named LAN arguments with Rust. Tested TCP and UDP forwarding at startup and both switches with fragmented frames, MAC moves and disconnects. | Physical TAP traffic, guest forwarding end to end, per-adapter rule editing, Windows host transport. |
| VM controls | Saved machine launch, serial QMP and RFB frames. Socket tests exercise fragmented pointer mode changes, relative motion, overlapping CopyRect updates, extended key negotiation, keyboard LED messages, key releases under backpressure and visible versus hidden refresh timing. Disposable VM checks cover media, adapter toggles, capture, Ctrl+Alt+Del, save rollback and startup link ordering. Running and paused guests resume with matching RAM under x86 TCG. Tests cover file collisions and failed suspend rollback. | Host lock synchronization, physical keyboard layouts, IME, relative motion at screen edges, guest carrier and key behavior, display recovery, nonblocking startup, Windows ARM optical drives on resume, advanced networking. |
| Machine options | Rust and Blood offline drive and network changes compared, including saved media and connection flags. Machine view renders media and link changes. Offline and live option edits, full screen state, RFB resize negotiation and guest resolution frames. Rust and Blood disk comparisons exercise all three power-off policies. Two simultaneous guest shutdowns took snapshots while a monitor exit skipped the action. | Verify native full screen transitions, resizing inside interactive guests, and settings geometry. Compare scaling on mixed-DPI monitors. |
| Hardware Inspector | Seven read-only QEMU monitor views, per-CPU registers, processor overview, PCI devices, sorted memory regions and the hardware object tree. Saved-machine checks verify replies and unchanged power state for running and paused guests. | Compare native scrolling and additional platforms. CPU rows, PCI and map text are compared with Rust. Blood explicitly marks stepping and editing unavailable. Firmware, history and other advanced controls remain open. |
| Powered-off hardware | CPU, memory, sound, acceleration, graphics, firmware and legacy PC board settings. The saved XP configuration boots in QEMU and its ordered launch arguments match Rust. | Compare device editors and disk operations. Verify interactive settings geometry across window sizes. |
| Snapshots | Local disk trees, independent disks, restore, rename, offline merge and interrupted deletion compared with Rust. Packed live and offline commits and branch merges compare guest bytes after restore, including retry after a second stream fails. QEMU tests exercise paused and running capture, guest RAM, live commits, branch streaming, writes during disk switches and recovery after interrupted merges. AutoProtect engine tests cover running and paused guests, interval, failed capture and retention with a manual snapshot. | Schedule settings, desktop timer and multiple guests, external disks, multi-disk packed merges, accelerator and Rust migration interoperability, native page geometry. |
| Deletion | Disposable Rust and Blood fixtures cover suspended state, local disks, snapshots, board files, captures, logs, linked clone protection, retained external and unrelated data, partial failures and folder removal. Compressed base checks cover shared overlays, alternate UUID representations, unrelated machines and malformed headers. Blood also rejects a changed configuration. | Simultaneous live sessions, native dialog geometry and platform-specific paths need verification. |
| Cloning | Compare a powered-off full copy with Rust, including a layered disk, an independent raw disk, firmware, board files, renewed identity, occupied destinations and rollback on a missing disk. Rust reads a recompressed Blood full clone without its original base and QEMU checks the guest bytes. | Engine tests cover paused full and running linked snapshot copies, subsequent rename, deletion protection and rollback. The snapshot picker, live independent disks, linked compressed clones, native layout and progress reporting remain open. Blood rejects a board file that would overwrite a cloned disk. |
| Disk conversion | Rust and Blood round trips for standalone QCOW2, raw, IMG, VDI, VHDX and sparse VMDK files. Configured raw guest bytes resembling another image, shared sources, collisions, concurrent edits, cancellation, fold retry and guest bytes checked with Rust. | Split VMDK, incremental folding, startup scheduling, compaction controls, crash cleanup and power loss. |
| Export | Rust and Blood OVF XML compared for all catalog profiles. Multi-disk OVF and standalone QCOW2 copies checked against a snapshot chain and independent raw data. Additional conversions cover standalone sparse VMDK, VDI and VHDX. | Test native file choosers and conversion progress. Split VMDKs, packed snapshot chains, external data files and destinations without hard links need coverage. |
| Machine import | Rust and Blood review details, normalized configurations and guest disk data for VMX, OVF, OVA and loose images. Tests compare both compression settings, duplicate identifiers, distinct disks, name collisions and cleanup on failure. | Native picker, exact review geometry, conversion progress, broader XML and tar support, split disks and filesystems without hard links. |
| Storage | Raw and QCOW2 import, disk operations, attachment and preallocation. Blood validates the new base before creating an overlay. Both readers compare disk identity, capacity and live bytes on valid, torn and malformed images. Zero, uncompressed and Brotli blocks are compared separately, including invalid checksums and lengths. Blood serves packed bases to QEMU for QCOW2 and OVF export and VM launch. The launch suite tests direct and layered disks, failed starts and cleanup. The test checks a larger overlay with guest writes, a damaged base and a pre-existing socket path. Structured replies cover reads, errors and sparse allocation queries. | Shared servers, caching and writable packed storage. |
| Library and setup | Discovery, diskless, recommended and edited creation, selected startup and filename checks, USB and display defaults. | Complete saved schema, full launch plans and every guest boot path. |
| Cloud images | Selection, verified downloads, offline cache, 13 image profiles, two installed configurations with and without compression, exported disk contents and CIDATA accounts. Alpine validated the seed and reached login with the configured hostname. | Boot compressed installs and check package downloads in a connected guest. |
| macOS workstation | Home and default Alpine Create geometry, the Blood pulse drop, toolbar and experimental status label, search, tabs, file open, folder scan and summaries. Scene tests cover focus, hover, drag release, host shortcuts, the View menu, scrolled disk and network selectors, keyboard menu anchors, direct CPU, memory and disk entry and single-unit arrow keys, masked password selection, Unicode edits and simulated paste. Tests cover native pixel crops and translated pointer coordinates. Restart tests cover input preferences, the machine destination, QEMU override, saved close policy, library and tab restoration. Metal reached Alpine login, paused, switched tabs and resumed. Background closure retained the lock and force off allowed relaunch. | Compare Files, Devices, menus, dialogs, settings and machine layout. Verify native machine folder selection, quit and resizing. Check native QEMU selection and changes during live sessions. Verify password paste with a native window, IME and undo. Match numeric click selection and value dragging. Verify keyboard increments in native windows. Verify native menu scrolling. Both minimum-width Home views clip card text. Crash recovery remains open. |
| Linux | ARM64 launch argument comparisons cover TCG, KVM and WHPX. Linux CI builds the workstation in a disposable container and checks Home and default Alpine Create geometry, library rendering and restart with Vulkan. An ARM64 Xvfb fixture exercised the GTK picker for cancellation, folder selection, save, mixed-case ISO and multiple files. See the run result below for rendering. | Verify interactive windows, portal dialogs, input and guest lifecycle on real Linux desktops. Compressed .brimg import is missing. Argument checks do not establish hardware acceleration. Verify x64 independently. |
| Agent permissions | Compared global and per-machine decisions, adoption, denial precedence, missing files and linked Unix paths. Tested saved desktop permissions. | Windows paths. Blood denies undecodable path targets and disables access after damaged preferences. Rust resets to enabled and Ask. |
| Local MCP | Headless client handshake, tool descriptions, inventory and settings argument errors, offline hardware, local RAW and QCOW2 size and usage, forwarded ports, active shares, log length, VM summaries, templates, log tail over 8 MiB, offline screen error, socket and stdio cancellation and one-time decisions. One paused Alpine ARM64 frame matched Rust pixel-for-pixel after resizing from 1856 × 1260 to 1320 × 896 in an instrumented macOS run. | Disk usage on external paths and complex backing chains, suspension blockers, legacy device defaults, live settings changes, full tool set, guest-agent reconnects during file transfers, busy status, cursor comparison and screen latency under sustained load, log rotation on crash, audit logging, HTTP, reconnection, parallel requests, large transfers and other platforms. |
| Other targets | No complete platform comparison. | Complete Windows and Android front ends, MCP and Spaces. |

Rust remains primary. Blood release artifacts are experimental benchmarks only.
""")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("base", nargs="?", default="origin/develop")
    report(parser.parse_args().base)
