# EmuPilot on Android

The Android app runs virtual machines on the phone or tablet itself, with the QEMU that comes in the package and the same engine as the desktop. Nothing runs on a server. Guests are emulated, so an ARM64 guest is slow and a PC guest is slower. The app needs an ARM64 device with Android 9 (API 28) or later.

Download emupilot-<version>-android-arm64.apk from the [latest release](https://github.com/Forrest-Technologies/emupilot-workstation/releases/latest) and open it on the device. Each release installs over the last one and keeps its machines. A build you signed yourself has to be uninstalled first, because Android only updates an app signed with the same key.

## The library

The app opens with the list of machines. Tap one to see and change it, **New** to create an ARM64 machine or a PC, and **Media** for the installation images. The first machine, Alpine Linux, starts without any setup: sign in as **root** without a password.

To install something else, share its ISO with EmuPilot from the Files app and say whether it is for ARM64 or for x86_64. The app copies it and creates a machine that starts from it. Images can be renamed and deleted under **Media**. One that a machine still uses is not deleted.

## A machine

| Setting | What can be changed |
| --- | --- |
| Name | Any name. |
| Processors | 1 up to the cores of the device. |
| Memory | In steps, or typed in MiB. |
| Disk | Its size before the first start. Afterwards **Grow disk** makes it larger. |
| Starts from | The built-in Linux kernel (ARM64), installation media, or the disk, with UEFI or legacy BIOS for a PC. |
| Media | Which image is in the drive. |
| Network | Off, or NAT with a VirtIO or Intel e1000e adapter. |
| Forwarded ports | Ports of the device that lead to ports of the guest, such as 2222 to 22. |
| Screen | Fitted to the window of the device, or a fixed resolution. |

**More** has Duplicate, Snapshots, Discard saved state, and Delete. A suspended machine keeps its hardware until it is started or its saved state is discarded. Snapshots can be taken while the machine is off or running, renamed, deleted, and gone back to.

## The console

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

## What is missing

Only one machine runs at a time. There is no Secure Boot and no TPM, no sound, no shared clipboard or folders, no import of OVF or VMX, no network other than NAT, and no Hardware Inspector or MCP server. The keyboard of Android sends keys, not text, so letters that the US keyboard of the guest does not have do not arrive. Use guest shutdown where possible: when Android ends the app, the guest ends with it.

## What was tested

Everything that decides or draws is in modules without Android in them (app, console, model, canvas, keys). Their tests run on a desktop with **cargo test -p emupilot-android**. Setting EMUPILOT_ANDROID_PICTURES to a folder makes the test **pictures** write each screen there as a PNG, for a phone, a phone held sideways and a tablet. The package is built, signed and checked by CI. None of that shows how the app behaves on a device, so a release is tried on a phone before it is called good.

## Rebuild privately

The Rust source is Apache-2.0. The payload contains separately licensed QEMU, firmware, libraries, a fallback font and Alpine software. Releases publish that combined package. Before distributing your own, review the licenses, attribution and corresponding source requirements for the exact payload. A local preview signing key cannot update the released app.

Use a Linux shell with Bash, curl, dpkg-deb, coreutils, fonts-dejavu-core and the common Debian license files. Run **bash crates/android/stage.sh**. It checks each Termux package against the SHA-256 recorded in [packages.txt](packages.txt). That list was generated from an authenticated Termux ARM64 package index. If the rolling mirror drops a version, supply an existing cache via TERMUX_DEBS with files named after the package and a .deb extension. Keep the output outside Git. The build stages the executable and shared library files listed in [libraries.txt](libraries.txt) under lib/arm64-v8a. At runtime the app creates versioned library aliases and extracts only data assets into its private directory.

Download [Alpine Standard 3.25.1 for aarch64](https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/aarch64/alpine-standard-3.25.1-aarch64.iso). The packaging script checks its hash. On Windows use PowerShell 7, a JDK with keytool, Android SDK platform 36, build-tools 37.0.0, NDK r28c and stable Rust.

~~~powershell
rustup target add aarch64-linux-android
./crates/android/package.ps1 -Stage $stage -Iso $iso -Sdk $sdk -Ndk $ndk
~~~

Use -UpdateOnly only for a device that has already extracted the Preview 1 ISO. The script uses tar to extract the kernel and initramfs from the verified ISO. Pass local paths to the stage tree, ISO, SDK and NDK. The script writes the private APK to the ignored dist directory and verifies its signature and alignment. It stores a separate local testing key under the user's .android directory. Do not commit keys or payloads.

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
