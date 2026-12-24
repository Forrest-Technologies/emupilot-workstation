![EmuPilot Workstation](docs/emupilot.svg)

[![CI](https://github.com/Forrest-Technologies/emupilot-workstation/actions/workflows/ci.yml/badge.svg)](https://github.com/Forrest-Technologies/emupilot-workstation/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-Apache_2.0-57e5c1)](LICENSE)

EmuPilot Workstation is a virtual machine manager for Windows, written in Rust on top of QEMU. It has a built-in MCP server, so Claude Code, Cursor, Codex and other MCP clients can use the same VMs you do.

It is version 0.1 and still young. There is also an ARM64 Android preview and a serial console for Linux and macOS.

![The home screen, with buttons to create, open or import a machine and connect an AI agent](docs/screenshots/workspace.png)

## Features

- Creates ARM64 and x86_64 guests from an ISO.
- Imports VMX, OVF and OVA machines, and VMDK, VHD, VHDX, VDI, qcow2 and raw disks.
- Keeps disks compressed with Brotli and runs guests straight from them.
- Takes snapshots, and makes full or linked clones.
- Connects VMs over private networks.
- Runs guests that match the host CPU at hardware speed through Windows Hypervisor Platform. Other guests are emulated, which is much slower.
- Copies files to and from guests, by drag and drop, copy and paste, or a file window.
- Shares the clipboard and folders with Windows guests that have EmuPilot Tools installed.
- Shows and changes the registers, memory and devices of a running guest.

## Install on Windows

1. Install [QEMU for Windows](https://www.qemu.org/download/#windows). Hardware acceleration on ARM64 needs QEMU 11 or later. For acceleration on any host, turn on Windows Hypervisor Platform in Windows Features.
2. Open the newest of the [releases, which include previews](https://github.com/Forrest-Technologies/emupilot-workstation/releases) and download `windows-x64.zip` or `windows-arm64.zip`. The builds are not signed, so Windows may warn about them.
3. Extract the archive and run `emupilot-workstation.exe`. Leave the `emupilot-tools` files next to it.

If the app can't find QEMU, set the folder in **Edit > Preferences > QEMU and Drivers**.

| Action | Shortcut |
| --- | --- |
| Create a machine | Ctrl+N |
| Open a machine | Ctrl+O |
| Release keyboard and mouse | Ctrl+Alt |
| Switch tabs | Ctrl+Alt+Left / Right |
| Full screen | Ctrl+Alt+Enter |
| Snapshots | Ctrl+M |
| Inspect the hardware | Ctrl+I |
| Show or hide the machine list | F9 |

## Connect an agent

**Connect an AI agent** on the home screen shows the setup for your client with the correct path filled in. For Claude Code:

~~~powershell
claude mcp add --scope user emupilot-workstation "C:\Apps\EmuPilot\emupilot-workstation.exe" mcp
~~~

For clients that use an `mcpServers` block:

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

An agent can create VMs, see the screen, use the keyboard and mouse, and manage snapshots. Running commands and copying files requires a guest agent inside the VM. With EmuPilot Tools an agent can also read and set the guest's clipboard: text, pictures and files. There are also low-level tools for guest memory, CPU registers, devices and firmware.

By default, the app asks you before an agent first uses a VM, creates or deletes one, reaches its hardware, or touches files on your computer. It can use a VM it created without asking again. You can change the defaults in Preferences and override them for each VM. While an agent is working, a bar over the VM's screen shows what it is doing. **Take Control** on that bar stops it from changing anything until you hand the VM back. Each VM's folder has an `agents.log` of what agents did.

Read the [security notes](SECURITY.md) before you give an agent access.

## Copy files and the clipboard

| | Windows guest with EmuPilot Tools | Linux guest with the QEMU guest agent |
| --- | --- | --- |
| **VM > Transfer Files** | Both ways | Both ways |
| Drop files and folders on the guest's screen | To its desktop | To the desktop, or the home folder without one |
| Copy and paste files and folders | Both ways | No |
| Copy and paste text and pictures | Both ways | No |
| `copy_files` for agents | Both ways | Both ways |
| `clipboard` for agents | Yes | No |

The contents of files you copy are only sent when somebody pastes them. Dropped files never replace what is on the desktop. To keep the clipboards apart, turn off **Share the clipboard with the guest** in the settings of the machine.

You can't drag files out of the guest's window. Copy and paste them, or use **Transfer Files**. To get files from one guest to another, copy them to your computer first.

Update EmuPilot Tools in guests that have an older version. Text, pictures and dropped files work without that, but copying and pasting files does not.

## Snapshots

<img align="right" width="320" src="docs/screenshots/snapshots.png" alt="Snapshot history with Clean install, Configured and Current state">

Take a snapshot before you try something risky, then use **Go To** to return to it. **Clone** makes a separate machine from a snapshot.

Snapshots don't cover shared folders, so files a guest changed on your computer stay changed. Some configurations can't save guest memory. Returning to one of those snapshots is like powering on after a power failure.

Snapshots live with the VM and are not backups.

<br clear="right">

## Compressed disks

A compressed disk stays compressed. QEMU reads it through a small server in EmuPilot that decompresses only the blocks a guest asks for, so the disk is never unpacked to a file.

- **New machine**: choose **Keep the disk compressed** in the wizard.
- **Import**: choose the same when you import a machine or a disk. Every format that can be imported works, and it is compressed as it is read, without a temporary copy.
- **Existing machine**: power it off, then choose **Compress** for the disk in the settings. **Decompress** goes back to an ordinary disk.

What a guest writes goes to an ordinary qcow2 file first. When you power the machine off, EmuPilot moves those changes into the compressed disk. You can start the machine again at any time, and the rest moves after the next power off. While a machine has snapshots, new changes stay in ordinary files.

The compressed part is a `.brimg` file next to the machine. Only EmuPilot can read it, so export the machine or decompress the disk to use it elsewhere. To back a machine up, power it off and copy its whole folder. The `.qcow2` file is of no use without the `.brimg` file.

## Inspect the hardware

**VM > Inspect Hardware** (Ctrl+I) opens a window with the same low-level access that agents have:

![The Hardware Inspector with the registers and next instructions of a paused x64 guest](docs/screenshots/inspector.png)

- **Processor**: registers, privilege level, flags and the next instructions. Click a register to change it, or an instruction to run until the guest gets there.
- **Memory**: a map of the machine and a hex view that highlights bytes as they change. Type over bytes and press Enter to write them.
- **Devices**: PCI devices with their addresses and configuration space, which you can edit. You can also raise interrupts.
- **Firmware**: ACPI tables and UEFI variables, for viewing only.

The window can pause and resume the guest, but does nothing else to it until you choose **Allow Changes**. A wrong write can crash the guest or damage its data, so take a snapshot first.

Changing registers requires an emulated guest. Stepping and virtual addresses work on emulated guests and on hardware-accelerated ARM64 guests, not on accelerated x86_64 guests.

## Other platforms

| Host | Status |
| --- | --- |
| Android, ARM64 | Preview app that runs one ARM64 or x86_64 guest at a time, emulated. You have to build the APK yourself. See the [Android README](crates/android/README.md). |
| Linux, x86_64 and ARM64 | Serial console only, emulated. The builds need glibc 2.39 or later, as in Ubuntu 24.04 and Debian 13. |
| macOS, Intel and Apple Silicon | Serial console only, emulated |

For the serial console, download `emupilot-console` for your system from the same release. You need `qemu-img` and `qemu-system-x86_64` on your PATH, and an x86_64 ISO that boots from BIOS and has a serial login. Alpine Virt works:

~~~sh
tar -xzf emupilot-console-*.tar.gz --strip-components 1
./emupilot-console create-pc lab alpine-virt-3.25.1-x86_64.iso
./emupilot-console run lab/Linux.ftvm
~~~

This creates the VM in a new `lab` folder with networking off. Input is sent a line at a time. These commands control the VM: `~pause`, `~resume`, `~snapshot NAME`, `~suspend`, `~shutdown` and `~off`, which forces it off.

The console can also import a machine or disk, and compress the disks of a machine that is off:

~~~sh
./emupilot-console import disk.vmdk machines --compress
./emupilot-console compress lab/Linux.ftvm
./emupilot-console decompress lab/Linux.ftvm
~~~

Your input is echoed, including passwords, and guest output goes straight to your terminal. Only run guests you trust.

## Build from source

On Windows you need [stable Rust](https://rustup.rs/) with the MSVC toolchain, the Visual Studio C++ build tools and a Windows SDK.

~~~powershell
git clone https://github.com/Forrest-Technologies/emupilot-workstation.git
cd emupilot-workstation
cargo run --locked -p emupilot-workstation
~~~

`./build.ps1` builds the app and EmuPilot Tools for x64 and ARM64 into `dist`. It needs the MSVC libraries for both.

See [CONTRIBUTING.md](CONTRIBUTING.md) for tests and the crate layout.

## License

[Apache 2.0](LICENSE). QEMU, guest drivers and operating systems are separate downloads with their own licenses. See [THIRD_PARTY.md](THIRD_PARTY.md).
