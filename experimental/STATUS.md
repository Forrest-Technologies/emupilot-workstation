# Blood workstation status & gap report

Rust remains the primary application and behavior reference. Blood is an independent experimental implementation for side-by-side benchmarking with disposable machines. Blood archives (`experimental-blood-benchmarks-{platform}.tar.gz`) are published alongside the Rust release without touching production installers, signing, or auto-updates.

## Gap report against develop at 2a818a617a18

Of 246 Rust files including tests, **39 have mapped comparisons**, **58 have documented partial checks**, and **149 have no recorded comparison**. Counts include tests and do not measure feature parity.

| Area | Evidence | Remaining work |
|---|---|---|
| Unix workstation (`desktop`) | Metal and ARM64 Vulkan headless checks for Home, Create, library, restart, and Snapshots. Blood colors, droplet and title stay within existing controls. Added Inspector shortcut (`Ctrl+I`/`Cmd+I`), File → Export to OVF, Seamless ↔ Console View switching, and AutoProtect Schedule UI on the Snapshots page. | Full interactive comparison of remaining dialogs, file drop, resize and mixed-DPI scaling on native macOS and Linux desktops. |
| Machines, storage & core (`core`, `machine`, `tools-proto`) | All 3 `tools-proto` files mapped (`lib.rs`, `copied.rs`, `disk.rs`). Added `net.rs`, `display/clipboard.rs`, `dbus.rs`, `display/{bus,mod}.rs`, `forward.rs`, `host.rs`, `shares.rs`, `update.rs`, `process.rs`, `unix_process.rs`, `hardware/{gdb,packets,paging,firmware,probe,trace,tap,code}.rs`, and `hardware/atlas/*` (107 tests) with `blood-bench` CLI hooks. | Remaining `core/hardware/{extract,running}` modules, native tap lifecycle, full disassembly, and sustained load / crash recovery tests. |
| Guest integration & MCP (`mcp`) | Private workstation Unix socket, one-time permission prompts, `list_vms`, `get_vm`, resources (summary/templates/logs/screenshots), Streamable HTTP checks (`mcp_http.blood`), flattened device tree listing (`mcp_devicetree.blood`), and all **21 MCP tools** (`mcp_tools.blood`, `mcp_analysis.blood`) wired into live `tools/call` routing with `.Operate`/`.Hardware` permission enforcement (190 workstation tests). | Live QEMU/Tools execution backends for all 21 tools, live HTTP listener, concurrent requests, and audit logging. |
| Linux Spaces & Guest Tools (`space`, `tools`) | Standalone Blood packages `experimental/space` (`elf`, `tree`, `users`, `filter`, `images`, `pace`, `power` — 15 tests) and `experimental/tools` (`session`, `drive`, `remote`, plus platform stubs — 3 tests) pass `blood check`, `lint --dead`, `test --release`, and `build --release` with zero diagnostics. | Linux kernel syscall/seccomp/pty runtime for Spaces; full Guest Tools daemon integration. |
| Windows & Android (`app`, `winkit`, `android`) | Platform launch arguments compared where applicable. | Upstream Blood (`anomalyco/blood`) currently ships compiler releases only for `macos-arm64`, `linux-x86_64`, and `linux-arm64`. Windows and Android front ends are blocked on upstream Blood platform targets. |
| Delivery & Release (`blood.yml`, `release.yml`) | Rolling stable Rust, latest Blood, zero-diagnostic gate across all 4 Blood packages (`blood-bench`, `emupilot-blood`, `emupilot-space`, `emupilot-tools`), drift manifest, and isolated side-by-side release artifacts. Linux container build now exports `emupilot-blood` into `target/experimental/` for Linux x64/ARM64 release tarballs. | Verify hosted CI runs on all 3 release hosts (`macos-15`, `ubuntu-24.04`, `ubuntu-24.04-arm`). |

## Verification commands

```sh
git fetch origin develop
python3 -B -W error experimental/gaps.py origin/develop
python3 -B -W error experimental/parity.py
python3 -B -W error -m unittest discover -s experimental -p 'test*.py'
bash experimental/pre-pr.sh origin/develop --require-qemu
```

Read the generated `target/experimental/GAPS.md` for the live inventory and run results. See the [benchmark guide](README.md) for prerequisites, fixtures and platform limits.
