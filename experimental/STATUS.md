# Blood workstation status & gap report

Rust remains the primary application and behavior reference. Blood is an independent experimental implementation for side-by-side benchmarking with disposable machines. Blood archives (`experimental-blood-benchmarks-{platform}.{tar.gz,zip}`) are published alongside the Rust release for all 7 release platforms (`macos-arm64`, `macos-x64`, `linux-x64`, `linux-arm64`, `windows-x64`, `windows-arm64`, `android-arm64`) without touching production installers, signing, or auto-updates.

## Gap report against develop at 81df1f29a641

Of 246 Rust files including tests, **39 have mapped comparisons**, **92 have documented partial checks**, and **115 have no recorded comparison**. Counts include tests and do not measure feature parity.

| Area | Evidence | Remaining work |
|---|---|---|
| Unix workstation (`desktop`) | Metal and ARM64 Vulkan headless checks for Home, Create, library, restart, and Snapshots. Blood colors, droplet and title stay within existing controls. Added Inspector shortcut (`Ctrl+I`/`Cmd+I`), File → Export to OVF, Seamless ↔ Console View switching, and AutoProtect Schedule UI on the Snapshots page. | Full interactive comparison of remaining dialogs, file drop, resize and mixed-DPI scaling on native macOS and Linux desktops. |
| Machines, storage & core (`core`, `machine`, `tools-proto`) | All 3 `tools-proto` files mapped (`lib.rs`, `copied.rs`, `disk.rs`). Added `net.rs`, `display/clipboard.rs`, `dbus.rs`, `display/{bus,mod}.rs`, `forward.rs`, `host.rs`, `shares.rs`, `update.rs`, `process.rs`, `unix_process.rs`, `packed/{sink,writer}.rs`, `hardware/{gdb,packets,paging,firmware,probe,trace,tap,code}.rs`, `hardware/atlas/*`, `hardware/extract/*`, and `hardware/running/*` (122 tests) with `blood-bench` CLI hooks. | Live guest orchestration, DOS relocation recovery, PE import repair, native tap lifecycle, full disassembly, and sustained load / crash recovery tests. |
| Guest integration & MCP (`mcp`) | Private workstation Unix socket, one-time permission prompts, `list_vms`, `get_vm`, resources (summary/templates/logs/screenshots), Streamable HTTP checks (`mcp_http.blood`), flattened device tree listing (`mcp_devicetree.blood`), and all **21 MCP tools** (`mcp_tools.blood`, `mcp_analysis.blood`) wired into live `tools/call` routing with `.Operate`/`.Hardware` permission enforcement (190 workstation tests). | Live QEMU/Tools execution backends for all 21 tools, live HTTP listener, concurrent requests, and audit logging. |
| Linux Spaces & Guest Tools (`space`, `tools`) | Standalone Blood packages `experimental/space` (`elf`, `tree`, `users`, `filter`, `images`, `pace`, `power` — 15 tests) and `experimental/tools` (`session`, `drive`, `remote`, plus platform stubs — 3 tests) pass `blood check`, `lint --dead`, `test --release`, and `build --release` with zero diagnostics. | Linux kernel syscall/seccomp/pty runtime for Spaces; full Guest Tools daemon integration. |
| Windows & Android (`app`, `winkit`, `android`) | Standalone Blood packages `experimental/winapp` (`winkit`, `theme`, `keyboard`, `pace`, `inspector`, `launch` — 31 tests) and `experimental/android` (`keys` — 11 tests) pass `blood check`, `lint --dead`, `test --release`, and `build --release` with zero diagnostics. Built natively on `windows-x64` and cross-compiled for `windows-arm64`, `macos-x64`, and `android-arm64` via Blood `0.0.28`. | Native Win32/D2D window loop and dialogs in `winapp`; native Android Activity/JNI/Surface/terminal modules in `android`. |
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
