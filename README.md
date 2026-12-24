![EmuPilot Workstation](docs/emupilot.svg)

[![Rust](https://github.com/Forrest-Technologies/emupilot-workstation/actions/workflows/ci.yml/badge.svg)](https://github.com/Forrest-Technologies/emupilot-workstation/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-Apache_2.0-57e5c1)](LICENSE)

**Give your agent a machine you can watch, pause, and take back.**

EmuPilot is a native Windows desktop for QEMU, written in Rust. Open a guest console, take a snapshot, then let an authorized MCP client work in that same VM. Watch what it does and take control when you need to.

## One lab, two ways to drive it

- **From the desktop** — Create a machine from an ISO, import VMX, OVF, OVA or disk images, and switch between sessions. Configure hardware, attach media, and connect machines on a private network.
- **From an MCP client** — Inspect screens, send input, and manage machines. Guest commands and file operations require a supported guest agent. Separate permissions govern machine operations, hardware access, deletion, and host folders.
- **When an experiment goes sideways** — Pause the guest, restore a snapshot, or branch into a clone. Memory snapshots depend on the accelerator. Keep independent backups of important disks.

QEMU runs the guests. EmuPilot manages them through QEMU processes and protocols. The desktop currently depends on Win32 and Direct2D. Windows ARM64 and x64 are the build targets. Linux and macOS hosts are future work.

## Start from source

Install [Rust stable](https://rustup.rs/) with the MSVC toolchain, Visual Studio C++ build tools, a Windows SDK and [QEMU for Windows](https://www.qemu.org/download/#windows). Use a build with qemu-img and the system emulator for your guest architecture. For hardware acceleration on Windows ARM64, use QEMU 11 or later and enable Windows Hypervisor Platform.

~~~powershell
git clone https://github.com/Forrest-Technologies/emupilot-workstation.git
cd emupilot-workstation
cargo run --locked -p emupilot-workstation
~~~

Choose **Create a machine** and select your installation media. If QEMU lives outside the usual locations, select its directory under **Edit → Preferences → QEMU and Drivers**.

| Action | Shortcut |
| --- | --- |
| Create or open a machine | Ctrl+N or Ctrl+O |
| Release captured input | Ctrl+Alt |
| Switch sessions | Ctrl+Alt+Left or Right |
| Toggle full screen | Ctrl+Alt+Enter |
| Snapshot history | Ctrl+M |
| Toggle the library | F9 |

## Connect an agent

Choose **Connect an AI agent** to generate the configuration for your client. The server runs over standard input and output. For a client using the mcpServers format, point it at your own executable.

~~~json
{
  "mcpServers": {
    "emupilot-workstation": {
      "command": "C:\\Apps\\EmuPilot\\emupilot-workstation.exe",
      "args": ["mcp"]
    }
  }
}
~~~

Use **Review permissions** on Home before granting access. Check **Machine configuration → Options → AI Agents** for VM overrides. Start with a disposable guest and leave host folders unshared. Treat guest output as untrusted. [Read the security notes](SECURITY.md).

## Build and contribute

Run `./build.ps1` from PowerShell for a release-mode workstation and both Windows guest companions in the dist directory. This requires the ARM64 and x64 MSVC libraries. Windows guest integration uses EmuPilot Tools. Drivers, OS media, and QEMU are separate downloads.

[Contributing](CONTRIBUTING.md) · [Migration and verification](docs/MIGRATION.md) · [Third-party software](THIRD_PARTY.md) · [Apache 2.0](LICENSE)
