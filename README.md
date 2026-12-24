![EmuPilot Workstation](docs/emupilot.svg)

[![Rust](https://github.com/Forrest-Technologies/emupilot-workstation/actions/workflows/ci.yml/badge.svg)](https://github.com/Forrest-Technologies/emupilot-workstation/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-Apache_2.0-57e5c1)](LICENSE)

[![Rust 2024](https://img.shields.io/badge/Rust-2024-e98a55?logo=rust)](Cargo.toml)
[![Windows builds](https://img.shields.io/badge/Windows-x86__64%20%7C%20ARM64-5088cf)](https://github.com/Forrest-Technologies/emupilot-workstation/actions/workflows/ci.yml)

# Give your agent a machine you can take back

Boot a VM. Save a checkpoint. Let an AI agent try the risky part while you watch the console. If the experiment goes sideways, pause it and roll back. If it works, clone it.

**EmuPilot Workstation** is an Apache-2.0 virtual machine manager written in Rust. The Windows desktop and ARM64 Android preview share a local QEMU engine. The desktop’s built-in MCP server lets an authorized client work in the same guest you see on screen.

[Get a Windows build](https://github.com/Forrest-Technologies/emupilot-workstation/actions/workflows/ci.yml?query=branch%3Amain) · [Build from source](#start-from-source) · [Try Android](crates/android/README.md) · [Contribute](CONTRIBUTING.md)

![EmuPilot’s dark Windows workspace with machine creation, import and agent controls](docs/screenshots/workspace.png)

## One lab, two ways to drive it

- **From the desktop** — Create a machine from an ISO, import VMX, OVF, OVA or disk images, and switch between sessions. Configure hardware, attach media, and connect machines on a private network.
- **From an MCP client** — Inspect screens, send input, and manage machines. Guest commands and file operations require a supported guest agent. Separate permissions govern machine operations, hardware access, deletion, and host folders.
- **When an experiment goes sideways** — Pause the guest, restore a snapshot, or branch into a clone. Memory snapshots depend on the accelerator. Keep independent backups of important disks.

## One Rust engine across four hosts

| Host | Architectures | What you can run |
| --- | --- | --- |
| Windows | x86_64 and ARM64 | Native Win32 and Direct2D desktop, MCP server and both Windows guest tools |
| Android | ARM64 | Local device preview with ARM64 and x86_64 guests, ISO import, serial and graphical consoles, snapshots and suspend |
| Linux | x86_64 and ARM64 | Rust serial console, engine tests and [opt-in QEMU boot tests](crates/core/tests/local_host.rs) |
| macOS | Intel and Apple Silicon | Rust serial console and engine tests |

Open a successful **Rust** run on main, sign in to GitHub and download **windows-x86_64** or **windows-arm64** under **Artifacts**. Extract the archive and keep both guest tools beside the workstation executable in `dist`. Install QEMU separately. These are development builds.

The [machine crate](crates/machine) plans guest hardware. The [core crate](crates/core) drives QEMU, manages disks and snapshots, and connects the console. The [Windows desktop](crates/app) and [Android NativeActivity](crates/android) put different controls on that engine. Linux and macOS have no desktop frontend yet. Android uses software emulation and [has a smaller feature set](crates/android/README.md#desktop-parity). CI signs and verifies a temporary Android test build. Bundled third-party binaries stay out of public artifacts.

### Run a guest from a Linux or macOS terminal

Download the matching **console** artifact and extract the tarball. Install QEMU with `qemu-img` and `qemu-system-x86_64` on your PATH. Use a trusted, BIOS-bootable x86_64 ISO with a serial login, such as Alpine Virt. The example creates a new folder with a sparse disk and networking disabled.

~~~sh
tar -xzf emupilot-console.tar.gz
./emupilot-console create-pc lab alpine-virt-3.25.1-x86_64.iso
./emupilot-console run lab/Linux.ftvm
~~~

Type commands one line at a time. Enter `~pause`, `~resume`, `~snapshot clean`, `~suspend` or `~shutdown` on a line of its own to control the VM. Run the same machine again to resume. The terminal echoes typed input, including passwords. Use disposable test accounts. Only open trusted configurations and guests, since guest output goes directly to your terminal.

### Branch an experiment

<img align="right" width="320" src="docs/screenshots/snapshots.png" alt="Snapshot history showing Clean install, Configured and Current state">

1. Install the guest and take a **Clean install** snapshot.
2. Set up your tools and take a **Configured** snapshot.
3. Let an agent run a task with the permissions you choose.
4. Use **Go To** to return to a checkpoint or **Clone** to keep a separate machine.

Snapshots cover the guest. Writes to shared host folders survive a rollback.

<br clear="right">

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

Run `./build.ps1` from PowerShell for both release-mode Windows desktops and both Windows guest companions in the dist directory. This requires the ARM64 and x64 MSVC libraries. Windows guest integration uses EmuPilot Tools. Drivers, OS media, and QEMU are separate downloads.

[Contributing](CONTRIBUTING.md) · [Migration and verification](docs/MIGRATION.md) · [Third-party software](THIRD_PARTY.md) · [Apache 2.0](LICENSE)
