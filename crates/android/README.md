# EmuPilot on Android

A terminal for Android that runs whole Linux systems, not one environment that everything has to be ported to. Take Debian for one thing, Arch for another and Alpine for a third, and use all of them, Android's own commands and the hardware of the device from the same prompt. AI agents can do the same through the built-in MCP server. No root is needed, and with it, or with the rights of adb, there is more.

~~~sh
apt install ffmpeg jq                                    # this is Debian, with its own packages
on arch pacman -S --noconfirm hugo                       # and that is Arch, from the same shell
curl -s https://example.com/feed.json | jq .items | on alpine wc -l
on adb pm list packages | grep camera                    # Android itself, with the rights of adb
on phone notify "Done" "The film is ready."              # what the device can do
on phone share debian /root/film.mp4                     # give it to a messenger
firefox-esr https://example.com                          # with a window, once a desktop is open
~~~

![The library, a terminal in Debian, and what agents can reach](../../docs/screenshots/android.png)

The app needs an ARM64 device with Android 9 (API 28) or later. Download emupilot-<version>-android-arm64.apk from the [latest release](https://github.com/Forrest-Technologies/emupilot-workstation/releases/latest) and open it on the device. Each release installs over the last one and keeps its spaces and machines. A build you signed yourself has to be uninstalled first, because Android only updates an app signed with the same key.

It also runs virtual machines, with their own kernel. See [Machines](#machines). How all of this works, and what comes next, is in [docs/ANDROID.md](../../docs/ANDROID.md).

## Spaces

A space is a Linux system in a folder of the app. **New** makes one from:

- one of the list: Debian, Ubuntu, Alpine, Arch Linux ARM, Fedora, Kali, openSUSE Tumbleweed, Void, Termux, or Debian with the current Python,
- any container image for ARM64, such as `node:22` or `ghcr.io/owner/name:tag`,
- or a root file system behind an https link, as .tar.gz, .tar.xz or .tar.zst.

Its programs are the ordinary ones of that system, installed with its own package manager. They run at full speed on the processor and the kernel of the device. Tap a space to open a terminal in it. Open as many as you like, of different spaces, next to each other. They go on when you leave the app, and a notification says so and can stop them all.

| Place | What is there |
| --- | --- |
| `/` | The files of the space. You are root in it, or the user you choose, as far as its programs can tell. |
| `/shared` | One folder that is the same in every space. |
| `/sdcard` | The storage of the device, once you allow it under **Menu > More rights**. |
| `on` | The way to everywhere else, see below. |

Settings of a space are its name, the user, and what its windows start with. An image that comes with a service, such as `nginx`, offers to run it. Servers in a space listen on the device itself. Android keeps ports below 1024 for itself, so a server that asks for port 80 gets 8080, and its window says so.

The files of all spaces are in the file manager of Android as well, and in every app that lets you pick a file: open its menu and choose EmuPilot.

### `on`, the way from one to the other

`on` is there in every space and on the device. It runs a command somewhere else, with the pipes, the terminal and the exit code it would have here.

| Command | Where it runs |
| --- | --- |
| `on debian make -j8` | In the space debian. `on -u ana debian` is another user of it. |
| `on android getprop ro.product.model` | On the device, with the rights of the app. |
| `on adb settings put system font_scale 1.1` | On the device, with the rights of adb. |
| `on root cat /data/system/packages.list` | On the device, as root, if it is rooted. |
| `on phone status` | In the app, with the hardware of the device. |

It starts in the folder where you are if that exists on the other side, as `/shared` and `/sdcard` do. Without a command it opens a shell, and `on` alone lists what there is.

### The terminal

It has 24-bit color, a history of 10,000 lines, the mouse for programs that want it, and links that can be touched. A row of keys has what the keyboard of Android lacks: Esc, Tab, Ctrl, Alt, the arrows and more. Hold a finger on a word to select it. Pinch to change the size of the letters. A keyboard on USB or Bluetooth works as on a computer.

### Programs with windows

A space can show programs with windows, in the same app and without a viewer from elsewhere. Its page has two ways:

- **Desktop** opens a whole one, and asks once which:

  | Desktop | What it is |
  | --- | --- |
  | Small | A panel, a menu and windows (IceWM), with buttons that fingers can hit. About 400 MB. |
  | Full | Xfce, as on a computer. About 600 MB. |
  | Your own | Whatever a command starts, such as `openbox-session`. |

- **Apps** lists the programs that are installed and have windows. Each one starts on a display of its own, which it fills like an app of Android. While a desktop is open, it starts there instead.

What is needed for that is installed the first time, with the package manager of the space, which takes about a minute. That works with Debian, Ubuntu, Kali, Alpine, Arch, Fedora, openSUSE and Void, and not with Termux. Commands in a terminal of the space find its desktop by themselves, and so do those of other spaces that have none.

The picture uses the same fingers as the [console of a machine](#the-console-of-a-machine). It takes the size of the window, and **Room for windows** in its menu makes more fit on it. Letters arrive as they were typed, in any language and with any keyboard. What is copied on one side can be pasted on the other. The desktop goes on when its window is closed, and **Shut it down** ends it.

Firefox works with its own sandbox. Browsers made from Chromium, and programs made with Electron, do not start with theirs, because it needs namespaces that Android keeps to itself. The app starts them without it, and in a terminal it is `chromium --no-sandbox`. Without a window, `chromium --headless --no-sandbox --screenshot=/shared/page.png https://example.com` takes a picture of a page.

There is no sound yet, and the graphics processor of the device is not used, so films and 3D are slow.

## More rights

Android gives an app few rights. **Menu > More rights** gets more, all of them only if you say so:

| What | How | What it brings |
| --- | --- | --- |
| Rights of adb | On the device alone with wireless debugging, with a computer, or with Shizuku. They last until the device restarts. | `on adb`: install and stop apps, change settings, grant permissions, read the log, see and use the screen. |
| Root | On a device that is already rooted | `on root`: everything. `on adb` works too, and only has the rights of adb. |
| Keep programs running | One tap, all of it only with the rights of adb | Android no longer ends programs that nobody looks at, or when there are more than 32 of them. |
| All files of the device | One tap | `/sdcard` in every space. |
| The screen | The accessibility service of EmuPilot | Agents and scripts see and use the screen without the rights of adb. |
| Administrator | One tap | Locking the screen. To uninstall EmuPilot later, take this away in the settings of Android first. |

## The device from a shell

`on phone` alone lists what the app can do, and `on phone help WHAT` says more.

| Words | What they do |
| --- | --- |
| `status` | Model, battery, storage, network, screen, and which rights there are. |
| `see`, `read` | A picture of the screen, or what is on it in words, with the place to tap for each button. |
| `tap`, `swipe`, `type`, `key` | Fingers and keys. |
| `apps`, `open`, `share` | Lists and opens apps and links, and gives a file of a space to another app. |
| `clipboard`, `notify`, `speak`, `vibrate`, `torch`, `volume` | What their names say. |
| `sensors`, `location`, `lock` | Measures, finds the place, locks the screen. |

~~~sh
on phone see > /shared/now.png
on phone sensors light
make && on phone notify "Built" || on phone vibrate 800
~~~

## Agents

EmuPilot is an MCP server on the device. An agent can

- run commands in every space, follow long ones, open a terminal that you see and can type into, read and write files, and make and delete spaces,
- open a desktop in a space, start programs with windows, and see and use them with mouse and keyboard,
- use everything from `on phone`,
- create, change, start, clone and delete virtual machines, take snapshots of them and go back, work inside of them, and look into their hardware and memory. These are the same tools as on the desktop.

- **An agent on the device**, such as Claude Code in a space: `claude mcp add emupilot -- on phone mcp`. No setting is needed for that, because programs in spaces have the rights of the app anyway.
- **An agent somewhere else**: turn on **Menu > Agents (MCP) > Agents may connect**, and copy the address and the token, or the finished command for Claude Code. At first only this device is let in, which includes a computer with `adb forward tcp:7337 tcp:7337`. If another app has that port, EmuPilot says so, and **New token** takes another one. **From** lets the network in as well.

Whoever has the token can do all of this, so treat it like a password. The connection is not encrypted, so let the network in only where you trust it. Read the [security notes](../../SECURITY.md).

### You decide what they do

While an agent works, the app says so, and a tap shows **Agents at work**: which agents there are, what they do right now, and each step they took, which can be copied. A notification tells you when one waits for you while you use something else. A short question can be answered right there. A long one has to be opened, because you should see all of what you allow.

**To change something** says what agents may do:

| | |
| --- | --- |
| They ask first | At first. Before something changes, and before they see something private, such as the screen or the clipboard, you are asked. Allow it once, or all of that kind, or everything from this agent, until EmuPilot closes. |
| They only look | They change nothing, whoever they are. |
| They just do it | Nobody is asked, and you still see what they do. |

**Take control** stops them at once, also in the middle of a list of steps, until you hand back. They can still look at spaces and machines meanwhile. **Stop** ends a command that one of them started.

This is an agreement with agents that use these tools, and no lock. A command that you allow in a space has the rights of the app. What you type as `on phone` yourself is not asked for.

## Machines

A space shares the kernel of Android. What needs its own, such as Docker, kernel modules, another system than Linux or programs for x86_64, runs in a virtual machine, with the QEMU that comes in the package and the same engine as the desktop. Guests are emulated, so an ARM64 guest is slow and a PC guest is slower.

Machines are in the library below the spaces. Tap one to see and change it, **New** to create an ARM64 machine or a PC, and **Menu > Installation media** for the installation images. The first machine, Alpine Linux, starts without any setup: sign in as **root** without a password.

**New > Ready-made Linux machine** downloads a system that is installed already from the distribution itself, such as Debian, Ubuntu, Fedora or Alpine, checks it, and sets it up with the user and the password that you choose.

Select **New → Choose ISO** to browse Android files and choose ARM64 or x86_64. EmuPilot copies the ISO and creates a machine that boots from it. For an existing powered-off machine, open **Installation media → Choose ISO** and select **Use in** with the machine’s name. To keep a copy without creating a machine, choose the ISO from the Installation media library. Opening or sharing an ISO from Files also works. The disk of a machine from elsewhere (.qcow2, .vmdk, .vhdx, .vdi) can be opened the same way. Images can be renamed and deleted there. One that a machine still uses is not deleted.

EmuPilot checks the ISO label and filename for a guest profile when creating a machine. Under **Type**, choose any guest for the selected architecture, including the generic PC, older PC and ARM64 profiles. Unrecognized images are still usable. Attaching an ISO to a machine with an existing disk keeps its hardware.

Changing **Type** applies the guest's hardware defaults. It keeps an existing disk and its contents. For example, to retry a 32-bit XP installation, power off the PC and select **Type > Windows XP**. Use **Boot** to change the startup source without changing the hardware. **Disk controller** and **Display adapter** let you override the defaults. An installed system needs drivers for the hardware you select.

Android Back follows the same path as the arrow in the app. Leaving a console keeps the machine running.

### Settings of a machine

| Setting | What can be changed |
| --- | --- |
| Name | Any name. |
| Processors | 1 up to the cores of the device. |
| Memory | In steps, or typed in MiB. |
| Disk | Its size before the first start. Afterwards **Grow disk** makes it larger. |
| Starts from | The built-in Linux kernel (ARM64), installation media, or the disk, with UEFI or legacy BIOS for a PC. |
| Media | Which image is in the drive. |
| Network | Off, or NAT with a selectable network adapter. |
| Forwarded ports | Ports of the device that lead to ports of the guest, such as 2222 to 22. |
| Screen | Fitted to the window of the device, or a fixed resolution. |

**More** has Snapshots, Duplicate, Take its disk elsewhere, Discard the saved state, and Delete. **Take its disk elsewhere** writes a copy of the disk to `/shared` that EmuPilot and QEMU on other computers can use. A suspended machine keeps its hardware until it is started or its saved state is discarded. Snapshots can be taken while the machine is off or running, renamed, deleted, and gone back to.

### The console of a machine

A machine that starts from the kernel shows its serial terminal. Every other one shows its screen. **Term** and **Screen** switch between the two.

| On the screen | What it does |
| --- | --- |
| Tap | Click. |
| Move | Drag what is under the finger. As a trackpad: move the pointer, and tap twice and hold to drag. |
| Hold | Right click. |
| Two fingers, tap | Right click. |
| Two fingers, move | Scroll. |
| Pinch | Zoom in, and move around while zoomed. |
| **Touch** or **Pad** | The finger is where the pointer is, or it moves the pointer like a trackpad. Guests with a mouse that only moves relatively use the trackpad. |
| **Fit**, **1:1**, **200%** | How large the guest's picture is. At 1:1 one pixel of the guest is one pixel of the device. |

With **Screen** set to fit, the guest is asked for the resolution of the window, also after the device was turned. Guests with a VirtIO display driver follow.

**Type** opens the keyboard of Android. **Keys** shows a strip with Esc, Tab, Ctrl, Alt, Shift, the arrows, the function keys and common combinations such as Ctrl+Alt+Del. Ctrl, Alt and Shift stay held for the next key. A keyboard connected by USB or Bluetooth sends its keys to the guest as a PC keyboard would. In the terminal, a pinch changes the size of the text and a drag scrolls back.

**Power** has Pause, Restart, Shut down, Suspend, Power off, and Take snapshot. **Hide** removes the bars and leaves a small **Bars** button to get them back. Back opens the Power menu, so that a machine is not left by accident.

### The Hardware Inspector

The Inspector of the desktop is here too, for every running machine, and **Power > Inspector** opens it. It shows and changes what the guest cannot hide:

| Page | What is there |
| --- | --- |
| Machine | Processors with their registers in words, down to single bits, firmware variables and tables. |
| Programs | What runs in the guest, found in its memory without any help from it, and saving a program from memory as a file. |
| Code | Instructions where a processor is, step by step, or until it comes to a place. |
| Memory | Bytes, instructions or structures, as a processor or a program sees them. |
| Devices | The devices and their registers. |
| Changes | What is different since a moment that you remembered, and what was changed by hand, with **Undo**. |

Everything has a name and a path, and **Find** goes to it by a part of that. The values that agents see and change with `explore` and `adjust` are the same.

## Limits

- **A space is not a sandbox.** Its programs have the rights of the app, and could reach the files of other spaces. It keeps things tidy, but it does not lock anybody in. What you do not trust belongs in a virtual machine without a network.
- Programs that work a lot with small files are slower than on the device itself, because each time they name a file, the request is translated. Listing all of `/usr` takes about nine times as long, starting Python or compiling C between 15 and 30 percent longer, and pure computing as long as ever.
- Programs with windows have no sound and are drawn by the processor. Only X11 is there, which programs for Wayland use as well when they can.
- Not there: `mount`, containers inside a space, the sandbox of Chromium, debuggers that follow programs (gdb, strace), System V shared memory, and hard links on most devices, where a copy is made instead.
- Since Android 11, apps do not get to know the interfaces of the network, so `ip addr` in a space shows nothing. `on adb ip addr` does.
- The letters are those of the DejaVu fonts and of Android. Emoji have no color, and Chinese, Japanese and Korean are missing for now.
- The rights of adb end when the device restarts, and have to be given again.
- The app draws its own window and does not describe it to TalkBack yet.
- Android 17 only lets accessibility tools use the accessibility service while its Advanced Protection is on. The rights of adb work without it.

Virtual machines: only one runs at a time. There is no Secure Boot and no TPM, no sound, no shared clipboard or folders, no import of OVF or VMX, and no network other than NAT. The keyboard of Android sends keys to a machine, not text, so letters that the US keyboard of the guest does not have do not arrive. Use guest shutdown where possible: when Android ends the app, the guest ends with it.

## What was tested

- The engine for spaces has tests that run on any ARM64 Linux: `cargo test -p emupilot-space`. The systems in the list were installed and used on Linux with it, with their package managers, compilers, databases and servers.
- Desktops ran on Linux with the same engine: the small one on Debian, Alpine, Arch, Fedora, openSUSE and Void, the full one on Debian, and Firefox and Chromium. So did the tools with which agents use them.
- The app ran as a whole on Android 15, in a container on an ARM64 Linux machine, and was used by touch: spaces, terminals, the small desktop and the full one, single programs with windows, an Alpine machine with its Hardware Inspector, taking a disk elsewhere and opening one, rights of root through the service that adb and Shizuku use as well, `on phone` with these rights and with the accessibility service instead, and the files in the Files app.
- Agents did the same there over HTTP and through the socket: they were asked about in the app and in notifications, refused, stopped with **Take control** and allowed again, used the screen of the device and desktops of spaces, and made, started, saw and deleted a machine.
- **Not on a phone yet.** That container does not enforce SELinux as a phone does, and has no wireless debugging page, camera light, vibration, sensors, location or battery. A release is tried on a phone before it is called good.

The tests of desktops with real programs want a space that they may install into: set EMUPILOT_DESKTOP_SHELF to the folder with the spaces, EMUPILOT_DESKTOP_SPACE to the name of one, and for a whole desktop of any kind EMUPILOT_DESKTOP_KIND to `small`, `full`, a command, or `alone` and a program.

Everything that decides or draws is in modules without Android in them. Their tests run with `cargo test -p emupilot-android`. Those that start programs in spaces need the helper to be built first (`cargo build -p emupilot-space`) and an ARM64 Linux, and are left out elsewhere. Setting EMUPILOT_ANDROID_PICTURES to a folder makes the test **pictures** write each screen there as a PNG, for a phone, a phone held sideways and a tablet. The package is built, signed and checked by CI.

## Rebuild privately

The Rust source is Apache-2.0. The payload contains separately licensed QEMU, firmware, libraries, a fallback font and Alpine software. Releases publish that combined package. Before distributing your own, review the licenses, attribution and corresponding source requirements for the exact payload. A local preview signing key cannot update the released app.

Use a Linux shell with Bash, curl, dpkg-deb, coreutils, fonts-dejavu-core and the common Debian license files. Run **bash crates/android/stage.sh**. It checks each Termux package against the SHA-256 recorded in [packages.txt](packages.txt). That list was generated from an authenticated Termux ARM64 package index. Set `TERMUX_CACHE` to a directory outside Git to reuse verified downloads, as CI does. The script checks the SHA-256 again on every build. If the rolling mirror drops a version and the cache is empty, supply the pinned file via `TERMUX_DEBS` as `<package>.deb` or update the pin from the signed index. Keep the output outside Git. The build stages the executable and shared library files listed in [libraries.txt](libraries.txt) under lib/arm64-v8a. At runtime the app creates versioned library aliases and extracts only data assets into its private directory.

Download [Alpine Standard 3.25.1 for aarch64](https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/aarch64/alpine-standard-3.25.1-aarch64.iso). The packaging script checks its hash. On Windows use PowerShell 7, a JDK of version 17 or later with javac and keytool on the PATH, Android SDK platform 36, build-tools 37.0.0 (or another version with -BuildTools), NDK r28c and stable Rust.

~~~powershell
rustup target add aarch64-linux-android
./crates/android/package.ps1 -Stage $stage -Iso $iso -Sdk $sdk -Ndk $ndk
~~~

Use -UpdateOnly only for a device that has already extracted the Preview 1 ISO. The script uses tar to extract the kernel and initramfs from the verified ISO. Pass local paths to the stage tree, ISO, SDK and NDK. The script builds the app, the helper that starts the programs of spaces (`emupilot-space`), and the [Java classes](java/com/forresttechnologies/emupilot) that Android insists on. It writes the private APK to the ignored dist directory and verifies its signature and alignment. It stores a separate local testing key under the user's .android directory. Do not commit keys or payloads.

## Verification scope

Linux and macOS shared Rust tests can be run with the first command below. For the second, install qemu-img and qemu-system-aarch64 and set EMUPILOT_ARM_UEFI to the ARM firmware file. Optionally set EMUPILOT_QEMU_BIN to the executable directory. Setting EMUPILOT_TEST_ISO to the verified Alpine Standard image enables a keyboard login and serial confirmation. Use only the disposable Alpine live image for this test.

~~~sh
cargo test --locked -p emupilot-machine -p emupilot-tools-proto
cargo test --locked -p emupilot-machine local_arm64_machine -- --ignored --nocapture
~~~

The Linux test uses Linux QEMU binaries. APK signature checks, shared tests and cross-compilation cannot establish Android lifecycle, installation, guest execution or touch behavior. The Windows desktop and full engine remain the feature baseline. No non-Windows target has passed workstation parity checks.


For the desktop-engine integration test, set EMUPILOT_LIVE to a directory containing alpine.iso and its extracted boot/vmlinuz-lts and boot/initramfs-lts. Run the following in a disposable Linux environment with QEMU installed.

~~~sh
cargo test --locked -p emupilot-core --test local_host -- --ignored --nocapture
~~~

For the PC guest smoke test, point EMUPILOT_X64_ISO at an Alpine Virt x86_64 ISO with a serial login and set EMUPILOT_QEMU_BIN to the QEMU binary folder. Provide edk2-x86_64-code.fd and edk2-i386-vars.fd under its share directory. Run the following on Linux with QEMU installed.

~~~sh
cargo test --locked -p emupilot-core --test local_host x64_iso -- --ignored --nocapture
EMUPILOT_BIOS=1 cargo test --locked -p emupilot-core --test local_host x64_iso -- --ignored --nocapture
~~~
