![EmuPilot Workstation](docs/emupilot.svg)

[![CI](https://github.com/Forrest-Technologies/emupilot-workstation/actions/workflows/ci.yml/badge.svg)](https://github.com/Forrest-Technologies/emupilot-workstation/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-Apache_2.0-57e5c1)](LICENSE)
[![Roadmap](https://img.shields.io/badge/roadmap-public_board-57e5c1)](https://plan.forresttech.net/share/view/ce223a42-d38b-40ed-9e43-51e83853f507)

EmuPilot Workstation is a cross-platform virtual machine manager, written in Rust on top of QEMU. It has a built-in MCP server, so Claude Code, Cursor, Codex and other MCP clients can use the same VMs you do.

It runs on Windows, Linux, macOS and Android. Linux and macOS have a desktop preview and a serial console that also serves AI agents. On Android it is also a terminal that runs [whole Linux systems without root](#android), next to Android's own commands and the hardware of the device. It is version 0.1 and still young.

![The home screen, with buttons to create, open or import a machine and connect an AI agent](docs/screenshots/workspace.png)

## Features

- Creates ARM64 and x86_64 guests from an ISO, or downloads a Linux system that is installed already, such as Debian, Ubuntu, Fedora, Alpine or Arch, and sets it up with your user.
- Imports VMX, OVF and OVA machines, and VMDK, VHD, VHDX, VDI, qcow2 and raw disks.
- Keeps disks compressed with Brotli and runs guests straight from them.
- Takes snapshots, and makes full or linked clones.
- Connects VMs over private networks, with thirteen network adapters to choose from, so that old and unusual systems find one they have a driver for.
- Runs guests that match the host CPU at hardware speed through Windows Hypervisor Platform. Other guests are emulated, which is much slower.
- Copies files to and from guests, by drag and drop, copy and paste, or a file window.
- Shares the clipboard and folders with Windows guests that have EmuPilot Tools installed.
- Shows and changes the registers, memory and devices of a running guest, and says what they mean.
- Lists the programs that run in a guest, without installing anything in it, with a map of the memory of each and the functions of its libraries.
- Finds things by name wherever the guest loaded them this time: `kernel32!CreateFileW` is an address everywhere an address is asked for.
- Unpacks a packed program: it lets the program unpack itself, and saves the original as a file.

## Roadmap

The [public roadmap](https://plan.forresttech.net/share/view/ce223a42-d38b-40ed-9e43-51e83853f507) shows what is planned, what is being worked on and what is known to be broken. It is a read-only view of the planning board and needs no account. To report a bug or suggest something, [open an issue](https://github.com/Forrest-Technologies/emupilot-workstation/issues).

## Install on Windows

1. Install [QEMU for Windows](https://www.qemu.org/download/#windows). Hardware acceleration on ARM64 needs QEMU 11 or later. For acceleration on any host, turn on Windows Hypervisor Platform in Windows Features.
2. Open the newest of the [releases, which include previews](https://github.com/Forrest-Technologies/emupilot-workstation/releases) and download `windows-x64.zip` or `windows-arm64.zip`. The builds are not signed, so Windows may warn about them.
3. Extract the archive and run `emupilot-workstation.exe`. Leave the `emupilot-tools` files next to it.

The app looks for a newer release once a day, downloads it, and installs it the next time it starts. **Help > Check for Updates** does this right away. Running VMs keep running. Change this or choose whether to get previews in **Edit > Preferences > Workspace**. If the app may not write to its own folder, as in Program Files, it only tells you about new releases.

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

An agent can create VMs, see the screen, use the keyboard and mouse, and manage snapshots. Running commands and copying files requires a guest agent inside the VM. With EmuPilot Tools an agent can also read and set the guest's clipboard: text, pictures and files. There are also low-level tools for guest memory, CPU registers, devices and firmware. `explore` looks at the machine by names such as `cpu0/cr0`. `extract` lists the guest's programs, maps the memory of one, lists what its libraries offer, saves any of it as a file, and unpacks a packed program in a single call. `processor` and `memory` take a `program`, so an agent can search one program's memory, stop where it calls `kernel32!CreateFileW`, and ask who called what a processor is doing. `create_vm` and `change_vm` choose the network adapter. `create_vm` makes a VM from an ISO, from an installed disk, or from the image that a Linux distribution offers, which is ready within minutes, and it takes https links as well as files.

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

## Suspend and resume

On Windows, choose **Suspend Guest** while a VM is running to save its memory and stop the VM. Power it on again to resume. If QEMU cannot save the current hardware state, EmuPilot explains why and offers the options available for that guest.

- **Pause Guest** leaves memory in use. Powering off the computer or VM loses that state.
- **Hibernate Guest** uses the guest's own disk. It requires updated EmuPilot Tools and hibernation enabled in the guest. Wait for the guest to power off before shutting down the host. Power it on to continue.
- **Cancel** leaves the guest running. For full memory saves on a machine where Windows Hypervisor Platform blocks them, shut down the guest normally, select **Settings → Processors → Software emulation**, and start it again. Software emulation can be slower.

A disk-only snapshot does not save running programs. Resume a hardware memory image with the same accelerator used to save it.

## Running multiple machines

Starting a VM reserves capacity for its virtual CPUs, configured RAM, device overhead and caches. A paused VM still holds its reservation. If a start is refused, stop another machine, close other applications or reduce the requested resources while the machine is off. The launch check leaves the saved configuration unchanged.

Desktop guests run at reduced CPU priority. Several VMs can share processors. The launch check reserves at least one eighth of physical memory for other work and checks available Windows commit capacity. It counts the full promise to each guest even when some pages are already resident, so a later start can be refused conservatively. This check runs at startup and cannot prevent memory pressure from applications opened later.

Each MCP client uses a small relay process. The workstation limits active requests across clients and serializes heavy disk rewrites. A busy response means the caller can retry after other work finishes.

See [the platform and verification matrix](docs/feature-parity.md) for current gaps and host responsiveness checks.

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

EmuPilot checks the size of the write layers once a minute. It warns at 1 GiB and again when the size doubles. You can keep working. A normal shutdown lets EmuPilot compress eligible changes. Check the snapshot tree first if layers stay large.

The compressed part is a `.brimg` file next to the machine. Only EmuPilot can read it, so export the machine or decompress the disk to use it elsewhere. To back a machine up, power it off and copy its whole folder. The `.qcow2` file is of no use without the `.brimg` file.

## Inspect the hardware

**VM > Inspect Hardware** (Ctrl+I) opens a window with the same low-level access that agents have:

![The Hardware Inspector explaining the bits of a control register of a paused x64 guest](docs/screenshots/inspector.png)

- **Explore**: the whole machine as places with names, from a control register to a page table. Each bit says what it means, and changes wait until you choose **Write**.
- **Programs**: what runs in the guest, kept up to date. Click one to see what it has in memory, or choose **Unpack**. While a program is on display, **Find** searches its memory, and **Go to Address** takes names such as `libc!malloc`.
- **Processor**: registers, privilege level, flags and the next instructions. Click a register to change it, or an instruction to run until the guest gets there.
- **Memory**: a map of the machine and a hex view that highlights bytes as they change. Type over bytes and press Enter to write them.
- **Devices**: PCI devices with their addresses and configuration space, which you can edit. You can also raise interrupts.
- **Firmware**: ACPI tables and UEFI variables, for viewing only.
- **Changes**: what you and agents have changed here, with a way to take it back.

The window can pause and resume the guest, but does nothing else to it until you choose **Allow Changes**. A wrong write can crash the guest or damage its data, so take a snapshot first.

Changing registers requires an emulated guest. Stepping and virtual addresses work on emulated guests and on hardware-accelerated ARM64 guests, not on accelerated x86_64 guests.

### Review a saved driver log

On Linux and macOS, choose **Help → Review Log → Open Log**. Select a UTF-8 text file up to 4 MiB and 100,000 lines. Type a phrase or choose a preset such as **timed out** or **failed to load**. The search treats punctuation literally and ignores capitalization for A–Z.

Use **Previous** and **Next** to step through matching lines. Each match includes up to three lines before and after it. Long lines show an excerpt around the match. You can review a log while the VM is off.

### Compare mapped memory

On Windows, select a program in **Programs** and choose **Footprint**. You can also open `programs/<id>/footprint` in **Explore**. This view is available when EmuPilot can identify the program’s address map. It counts adjacent ranges as one span, even when their permissions differ. **Gaps** counts unmapped bytes between spans. These numbers describe address space, not resident RAM.

Choose **Pin Baseline**, then run the workload with the view open. **Peak** records the highest mapped total observed on refresh. **Added** and **Removed** compare addresses with the pinned map. If a program drops 4 MiB and maps 4 MiB elsewhere, both counters show 4 MiB. Changes between refreshes can go unseen.

Partial maps and programs with different identifiers do not update the comparison. **Replace Baseline** starts a new measurement. **Clear Baseline** discards it. Closing the inspector also clears it.

Open **Explore → memory** on Windows or **Memory map** on Linux and macOS to see the total physical address space covered by RAM, ROM, flash and devices. Overlapping regions count once in the total. The per-type figures can add up to more when two types cover the same addresses.

### Names instead of addresses

A system loads programs and libraries somewhere else each time it starts them, so an address from one run is worth nothing in the next. Names stay. Wherever an address is asked for, in the window and in the tools for agents, these work:

- `kernel32` or `libc`: where that library begins in the program on display. The ending is optional.
- `kernel32!CreateFileW`: a function that the library offers. `!CreateFileW` looks in all of them.
- `notepad+0x1234`, `libc!malloc+0x10`, `rsp+8`: sums with numbers, registers and symbols that were taught.

In **Explore**, each program has `areas`, the map of its memory with what every piece belongs to, and `functions`, what its libraries offer. Each processor has `callers`: who called what it is doing. This reads the export tables of Windows libraries and the dynamic symbols of ELF libraries in the guest's memory, so nothing has to be installed or taught. Functions that a library keeps to itself have no name there; teach symbols for those.

### Network adapters

New machines get the adapter that their system has a driver for. Others are in the settings of the machine: Intel adapters from the 82540EM to the 82576, VMware's VMXNET3, Realtek RTL8139, AMD PCnet, the DEC Tulip, and NE2000 for PCI and for the ISA bus of the first PCs, at port 0x300 and interrupt 10. TempleOS gets a PCnet, which is the only adapter its network stacks drive. Versions before 0.1.3 do not open a machine that uses one of the adapters that are new in 0.1.3.

### Unpack a program

Packed programs, such as those made with UPX, hide their code until they run. To get the original:

1. Set hardware acceleration to emulation in the settings of the machine, and start it.
2. Open **Programs** in the Hardware Inspector, choose **Unpack When It Starts**, and enter the name of the program.
3. Start the program in the guest.

The original is saved in the machine's folder, with its headers, imports and entry point repaired, so that disassemblers open it. Read the notes next to it: they say what could not be recovered. When a function has several names, memory does not say which one the program asked for, so the file can name another one than the original does.

**Unpack** next to a program that runs already saves it as it is now. Its entry point is then the one of its unpacker, because the right moment has passed. The same goes for guests that use hardware acceleration.

This knows the programs of DOS, Windows, ReactOS, Linux and TempleOS. In other systems it looks at which address spaces are in use, and names what it can recognize in them. Protectors that translate code into their own instructions, or that never have all of it in memory at once, can't be undone this way. Run software you don't trust only in a machine without networking and shared folders.

## Android

![The library, a terminal in Debian, and what agents can reach](docs/screenshots/android.png)

On a phone or tablet, EmuPilot is a terminal for whole Linux systems. They run directly on the kernel of the device, without root and without emulation:

- Debian, Ubuntu, Alpine, Arch, Fedora, Kali, openSUSE, Void, Termux, or any container image for ARM64, each with its own package manager. They are side by side, and `on arch COMMAND` runs something in another one from the same prompt.
- `on android`, `on adb` and `on root` run the commands of Android. The rights of adb come from wireless debugging on the device itself, a computer, or Shizuku.
- `on phone` uses the device: the screen, notifications, clipboard, sensors, location, speech, torch and more.
- Programs with windows, from a single one to a whole desktop, in the same app.
- An MCP server lets agents do all of that, those on the device and, if you allow it, those elsewhere. You see each step, are asked before something changes, and can take control at any moment.
- Virtual machines with their own kernel for the rest, with the Hardware Inspector. One ARM64 or x86_64 guest runs at a time, emulated.

It needs an ARM64 device with Android 9 or later. Download the APK from the [latest release](https://github.com/Forrest-Technologies/emupilot-workstation/releases/latest). The [Android README](crates/android/README.md) says how to use it and what it cannot do, and [docs/ANDROID.md](docs/ANDROID.md) how it works.

## Linux and macOS

| Host | Status |
| --- | --- |
| Linux, x86_64 and ARM64 | Desktop preview, serial console and MCP server. Optional KVM. The builds need glibc 2.39 or later, as in Ubuntu 24.04 and Debian 13. |
| macOS, Intel and Apple Silicon | Desktop preview, serial console and MCP server. Optional Hypervisor.framework. |

The Linux and macOS archives include both programs. Install QEMU, unpack the archive, and run `./emupilot-workstation`. On macOS you can also open **EmuPilot Workstation.app** in Finder. To build the desktop from source, run `cargo run --locked -p emupilot-desktop`. Open accepts a saved `.ftvm` anywhere.

New machines, imports and clones default to `~/EmuPilot`. Change the default in **Edit → Preferences**. To import a machine, choose **Import a machine** or drop a VMX, OVF, OVA or disk image on Home. Review the guest OS, firmware, location and disk compression before starting the copy.

For **Bridged** networking on Linux, enter the name of a TAP interface already attached to a host bridge and accessible to your account. EmuPilot leaves interface setup and teardown to the host. On macOS, enter a physical interface such as `en0` for QEMU’s vmnet backend. QEMU needs vmnet support and permission to use it. A bridged guest joins the external network directly. Use NAT if the host has no configured bridge or vmnet access.

Click a running guest or press **Ctrl+G** to capture input. Press **Ctrl+Alt** to release it. **Edit → Preferences** controls whether clicks, pointer movement and key presses capture input automatically. When closing a running guest, choose **Run in Background** to keep it running or **Cancel** to return to it. Closing the whole app in background mode minimizes its window. **Power Off** cuts power immediately and can lose unsaved work. Set the default under **Edit → Preferences**. **Automatic** uses KVM on Linux or Hypervisor.framework on macOS when the CPU matches and both the host and QEMU support it. Otherwise it uses software emulation. Automatic keeps older suspended machines and memory snapshots on emulation. New hardware memory images require their original accelerator. Select **Hardware acceleration only** to require acceleration or **Software emulation** to keep the same virtual CPU across hosts.

Use **File → Scan for Virtual Machines** to add existing machines and **Edit → Virtual Network Editor** to change the NAT and host-only networks or name LAN segments. The **View** menu controls display fitting, stretching and Seamless mode. With a guest that advertises Seamless support, open its applications from the launcher. Returning to Console View or changing tabs ends Seamless mode.

**Ctrl+B** powers on the selected VM. **Ctrl+Shift+P** pauses or resumes it. **Ctrl+I** opens Hardware Inspector, where you can view the memory map, firmware variables and hardware change history. Pause before single-stepping, running to a program counter, writing memory or editing a register. Register editing requires software emulation. **Ctrl+M** opens snapshot history.

The preview includes snapshots, clones, disk compression and live console controls. With EmuPilot Tools running, paste text into the captured guest and copy text or images back. Use **Devices → Send clipboard image to guest** to put an image on the guest clipboard. To disable sharing, turn off **Share text and images with EmuPilot Tools** in the machine’s settings. Use **Connect an AI agent** to copy the MCP configuration for the running workstation. **Review permissions** controls which requests require your approval. Windows still has additional inspector views and guest integration features.

User-owned Linux and macOS release builds check for updates and stage the desktop and console executables for the next start. Use **Edit → Preferences** to change automatic updates and preview selection. Managed installations and development builds can open release downloads from Help. Android release builds show a download button when a newer APK is available. Android handles installation.

The separate serial console has its own MCP mode for headless use. Avoid managing the same VM in two processes.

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

It can also serve agents over MCP, with the machines in a folder:

~~~sh
claude mcp add --scope user emupilot -- /path/to/emupilot-console mcp /path/to/machines --allow
~~~

Nobody can be asked for approval there. Without `--allow`, whatever would need approval is refused.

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
