# Blood workstation status & gap report

Rust remains the primary application and behavior reference. Blood is an independent experimental implementation for side-by-side benchmarking with disposable machines. Blood archives (`experimental-blood-benchmarks-{platform}.{tar.gz,zip}`) are published alongside the Rust release for all 7 release platforms (`macos-arm64`, `macos-x64`, `linux-x64`, `linux-arm64`, `windows-x64`, `windows-arm64`, `android-arm64`) without touching production installers, signing, or auto-updates.

## Gap report against develop at 6a30662

Of 246 Rust files including tests, **39 have mapped comparisons**, **150 have documented partial checks**, and **57 have no recorded comparison**. Counts include tests and do not measure feature parity.

| Area | Evidence | Remaining work |
|---|---|---|
| Unix workstation (`desktop`) | All 13 `crates/desktop` source files tracked (`closing`, `console`, `icons`, `import`, `updates` added in Wave 5). Metal and ARM64 Vulkan headless checks for Home, Create, library, restart, and Snapshots. Added Inspector shortcut (`Ctrl+I`/`Cmd+I`), File → Export to OVF, Seamless ↔ Console View switching, and AutoProtect Schedule UI (194 workstation tests). | Full interactive comparison of remaining dialogs, file drop, resize and mixed-DPI scaling on native macOS and Linux desktops. |
| Machines, storage & core (`core`, `machine`, `tools-proto`) | All 3 `tools-proto` files mapped (`lib.rs`, `copied.rs`, `disk.rs`), plus every non-test `core` and `machine` module ported (`packed/{sink,writer}`, `hardware/{gdb,packets,paging,firmware,probe,trace,tap,code}`, `hardware/atlas/*`, `hardware/extract/*`, `hardware/running/*` — 122 tests) with `blood-bench` CLI hooks. | Live guest orchestration, DOS relocation recovery, PE import repair, native tap lifecycle, full disassembly, and sustained load / crash recovery tests. |
| Guest integration & MCP (`mcp`) | Private workstation Unix socket, one-time permission prompts, `list_vms`, `get_vm`, resources (summary/templates/logs/screenshots), Streamable HTTP checks (`mcp_http.blood`), line-delimited JSON-RPC transport (`mcp_transport.blood`), flattened device tree listing (`mcp_devicetree.blood`), and all **21 MCP tools** (`mcp_tools.blood`, `mcp_analysis.blood`) wired into live `tools/call` routing with `.Operate`/`.Hardware` permission enforcement. | Live QEMU/Tools execution backends for all 21 tools, live HTTP listener, concurrent requests, and audit logging. |
| Linux Spaces & Guest Tools (`space`, `tools`) | **100% of non-test `crates/space` (16/16 modules, 30 tests)** and **100% of non-test `crates/tools` (14/14 modules, 14 tests)** ported into `experimental/space` and `experimental/tools`, passing `blood check`, `lint --dead`, `test --release`, and `build --release` with zero diagnostics. | Linux kernel syscall/seccomp/pty runtime for Spaces; full Win32 Guest Tools daemon integration. |
| Windows & Android (`app`, `winkit`, `android`) | Standalone Blood packages `experimental/winapp` (all 12 `dialogs/*` modules + `winkit`, `theme`, `keyboard`, `pace`, `inspector`, `launch`, `menus`, `form`, `bar`, `console`, `updates`, `agents` — **109 tests**) and `experimental/android` (`keys`, `model`, `rights`, `signs`, `windows`, `terminal`, `agents/*`, `inspect`, `watch`, `host`, `device` — **59 tests**) pass `blood check`, `lint --dead`, `test --release`, and `build --release` with zero diagnostics. Built natively on `windows-x64` and cross-compiled for `windows-arm64`, `macos-x64`, and `android-arm64` via Blood `0.0.28`. | Remaining `app` (`inspector/*`, `seamless`, `shell`, `surface`, `tray`, `unity`, `win`, `gfx`, `icons`) and `android` (`app/*`, `canvas`, `console`, `desktop`, `java`, `shell`) modules. |
| Delivery & Release (`blood.yml`, `release.yml`) | Rolling stable Rust, latest Blood (`0.0.28+`), zero-diagnostic gate across all 6 Blood packages (`blood-bench`, `emupilot-blood`, `emupilot-space`, `emupilot-tools`, `emupilot-android`, `emupilot-winapp`), drift manifest, and isolated side-by-side release artifacts for all **7 platforms** (`macos-arm64`, `macos-x64`, `linux-x64`, `linux-arm64`, `windows-x64`, `windows-arm64`, `android-arm64`). | Expand native GUI packaging on Windows and Android as front-end modules land. |

## Verification commands

```sh
git fetch origin develop
python3 -B -W error experimental/gaps.py origin/develop
python3 -B -W error experimental/parity.py
python3 -B -W error -m unittest discover -s experimental -p 'test*.py'
bash experimental/pre-pr.sh origin/develop --require-qemu
```

Read the generated `target/experimental/GAPS.md` for the live inventory and run results. See the [benchmark guide](README.md) for prerequisites, fixtures and platform limits.
