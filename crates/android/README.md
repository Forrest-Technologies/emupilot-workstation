# Android ARM64 device preview

The Android preview runs a local ARM64 QEMU process under the app UID. The Rust NativeActivity connects to QMP and RFB through Unix sockets in internal app storage. The test profile uses software emulation, 2 vCPUs, 1 GiB of guest memory, a sparse 2 GiB qcow2 disk and Alpine Standard 3.25.1 ARM64 live media. Preview 3 uses the desktop VM engine and .ftvm configuration files. It requests INTERNET for optional guest NAT, which defaults to off. No remote VM server is involved.

## Phone and tablet test

1. Download emupilot-<version>-android-arm64.apk from the [latest release](https://github.com/Forrest-Technologies/emupilot-workstation/releases/latest) and open it on the device. Each release installs over the last one and keeps its machines. A build you signed yourself has to be uninstalled first, because Android only updates an app signed with the same key. The app needs an ARM64 device with Android 9 (API 28) or later.
2. Select **Start VM**. Alpine uses direct kernel boot and a serial terminal. **Type** requests the system keyboard. **Keys** opens the scancode keyboard as a fallback. Sign in as **root** without a password. Check that **uname -m** prints **aarch64**.
3. **Video** switches to the graphical console. **Serial** returns to the terminal. Under **More**, test Pause, Resume, Snapshot and Suspend. The next launch of a suspended machine should restore its state. To discard current changes and return to a snapshot, use **Settings**, **Snapshots**, select a checkpoint, tap **Restore** and confirm.
4. Use **+ New** to create a machine. Tap values under **Settings** to change core count, memory, disk capacity before creation, boot mode and NAT. Power off the machine before editing. In Android Files, share a trusted ISO to EmuPilot and select **ARM64** or **x86_64** to match the guest. The app copies it into private storage and creates a UEFI machine. After installation choose disk boot. A live session normally loses unsaved changes on reboot.
5. Use guest shutdown when possible. Forced stops or Android reclaiming the app can interrupt disk writes. Use disposable data. Report the last visible screen, device model and OS version without personal information.

## Desktop parity

The Android UI uses the same Vm lifecycle implementation as Windows for launch, shutdown, pause, restart, snapshots and suspend. The Linux integration test covers serial login, pause, resume, suspend to disk, restore, snapshot rollback and deletion. Android execution remains an independent device gate.

Only one guest runs at once. The ARM64 APK includes ARM64 and x86_64 system emulators. PC guests use software translation and SATA storage. Settings > Boot cycles through UEFI and legacy BIOS modes, with ISO attached or disk only. This does not provide Secure Boot or TPM support. Concurrent tabs, the full disk and clone manager, OVF and VMX workflows, networking beyond NAT, audio, guest desktop integration, hardware debugging, MCP and approval UI remain incomplete on Android. Use of the shared engine alone does not establish feature parity. The Windows hardware debugger remains Windows-specific.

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
