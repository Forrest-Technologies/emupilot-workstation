# Blood workstation status & gap report

Rust remains the primary application and behavior reference. Blood is an independent experimental implementation kept in parity with Rust via CI. Side-by-side experimental Blood builds (`emupilot-{version}-android-arm64-blood.apk`, `emupilot-console-{version}-{linux,macos}-{x64,arm64}-blood.tar.gz`, `emupilot-workstation-{version}-windows-{x64,arm64}-blood.zip`, and `SHA256SUMS-blood`) are published alongside every Rust release without affecting production installers or auto-updates.

## Gap report against develop at 3d7a733

Of 246 Rust files including tests, **39 have mapped comparisons**, **177 have documented partial checks**, and **30 have no recorded comparison** (the remaining 30 are exclusively crate entrypoints `lib.rs`/`main.rs`/`build.rs`, 1 example, and Rust integration test files — **100% of non-test library/application modules across all 9 crates are now ported**). Counts include tests and do not measure feature parity.

| Area | Evidence | Remaining work |
|---|---|---|
| Unix workstation (`desktop`) | **100% of non-test `crates/desktop` files tracked (13/13)**. Metal and ARM64 Vulkan headless checks for Home, Create, library, restart, and Snapshots. Added Inspector shortcut (`Ctrl+I`/`Cmd+I`), File → Export to OVF, Seamless ↔ Console View switching, and AutoProtect Schedule UI (**194 workstation tests**). | Full interactive comparison of remaining dialogs, file drop, resize and mixed-DPI scaling on native macOS and Linux desktops. |
| Machines, storage & core (`core`, `machine`, `tools-proto`) | **100% of non-test `core`, `machine`, and `tools-proto` modules ported** (`packed/{sink,writer}`, `hardware/{gdb,packets,paging,firmware,probe,trace,tap,code}`, `hardware/atlas/*`, `hardware/extract/*`, `hardware/running/*` — **122 tests**) with `blood-bench` CLI hooks. | Live guest orchestration, DOS relocation recovery, PE import repair, native tap lifecycle, full disassembly, and sustained load / crash recovery tests. |
| Guest integration & MCP (`mcp`) | **100% of non-test `crates/mcp` modules ported**: private workstation Unix socket, one-time permission prompts, `list_vms`, `get_vm`, resources, Streamable HTTP (`mcp_http.blood`), line-delimited JSON-RPC transport (`mcp_transport.blood`), device tree listing (`mcp_devicetree.blood`), and all **21 MCP tools** (`mcp_tools.blood`, `mcp_analysis.blood`) wired into live `tools/call` routing. | Live QEMU/Tools execution backends for all 21 tools, live HTTP listener, concurrent requests, and audit logging. |
| Linux Spaces & Guest Tools (`space`, `tools`) | **100% of non-test `crates/space` (16/16 modules, 30 tests)** and **100% of non-test `crates/tools` (14/14 modules, 14 tests)** ported into `experimental/space` and `experimental/tools`, passing `blood check`, `lint --dead`, `test --release`, and `build --release` with zero diagnostics. | Linux kernel syscall/seccomp/pty runtime for Spaces; full Win32 Guest Tools daemon integration. |
| Windows & Android (`app`, `winkit`, `android`) | **100% of non-test `crates/app` + `crates/winkit` (`experimental/winapp`, 155 tests)** and **100% of non-test `crates/android` (`experimental/android`, 97 tests)** ported and verified with zero diagnostics. Built natively on `windows-x64` and cross-compiled for `windows-arm64`, `macos-x64`, and `android-arm64` via Blood `0.0.28+`. | OS-native FFI bindings (Win32 HWND/Direct2D/DXGI on Windows; Android JNI/NativeActivity/Surface on Android). |
| Delivery & Release (`blood.yml`, `release.yml`) | Rolling stable Rust, latest Blood (`0.0.28+`), zero-diagnostic gate across all 6 Blood packages (**612 Blood unit tests** total), drift manifest, and isolated side-by-side release artifacts for all **7 release platforms** (`macos-arm64`, `macos-x64`, `linux-x64`, `linux-arm64`, `windows-x64`, `windows-arm64`, `android-arm64`). | Keep side-by-side Blood packages updated alongside Rust changes via `experimental/parity.py` CI gate. |

## Verification commands

```sh
git fetch origin develop
python3 -B -W error experimental/gaps.py origin/develop
python3 -B -W error experimental/parity.py
python3 -B -W error -m unittest discover -s experimental -p 'test*.py'
bash experimental/pre-pr.sh origin/develop --require-qemu
```

Read the generated `target/experimental/GAPS.md` for the live inventory and run results. See the [benchmark guide](README.md) for prerequisites, fixtures and platform limits.
