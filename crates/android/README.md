# Android ARM64 device preview

This private test build runs a local ARM64 QEMU process under the app UID. The Rust NativeActivity connects to QMP and RFB through Unix sockets in internal app storage. The test profile uses software emulation, 2 vCPUs, 1 GiB of guest memory, a sparse 2 GiB qcow2 disk and Alpine Standard 3.25.1 ARM64 live media. It requests no Android permissions and provides no virtual network adapter. No Termux installation, root, KVM or remote server is needed by design.

This is an experimental console for one machine. Full VM management, snapshots, suspend, guest integration, networking, audio, hardware tools, agent approvals and MCP still need Android integration and device testing. Background execution is subject to Android reclaiming the app. Treat the guest as disposable. Stopping the VM, closing the activity or losing the app process can interrupt a disk write. Changes in a live session normally disappear after reboot.

## Phone and tablet test

1. Use an ARM64 device with at least 2 GiB free for installation and initial extraction. The manifest sets API 28 as the minimum. Device compatibility is unverified.
2. Open EmuPilot Preview and tap **Start VM**. Wait for the local Alpine login prompt. If launch fails, record the on-screen message.
3. Tap **Keys**, type **root** and tap **Enter**. At the live prompt try **uname -m**. The result should be **aarch64**. Use **123** for punctuation and function keys. Shift, Ctrl and Alt apply to the next key.
4. Try portrait, landscape, hiding the keyboard, Pause and Resume. Tap or drag over the guest for left-button input. The default Linux text console is primarily keyboard driven.
5. Use **poweroff** from the guest when possible. **Stop** followed by **Confirm** forces power off. Report the device model, Android version and last visible screen. Exclude personal information from screenshots.

## Rebuild privately

The Rust source is Apache-2.0. The payload contains separately licensed QEMU, firmware, libraries, a fallback font and Alpine software. The project does not publish those binaries. Before distributing a combined package, review the licenses, attribution and corresponding source requirements for the exact payload. A local preview signing key is unsuitable for production.

Use a Linux shell with Bash, curl, dpkg-deb, coreutils, fonts-dejavu-core and the common Debian license files. Run **bash crates/android/stage.sh**. It checks each Termux package against the SHA-256 recorded in [packages.txt](packages.txt). That list was generated from an authenticated Termux ARM64 package index. If the rolling mirror drops a version, supply an existing cache via TERMUX_DEBS with files named after the package and a .deb extension. Keep the output outside Git. The build stages the executable and shared library files listed in [libraries.txt](libraries.txt) under lib/arm64-v8a. At runtime the app creates versioned library aliases and extracts only data assets into its private directory.

Download [Alpine Standard 3.25.1 for aarch64](https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/aarch64/alpine-standard-3.25.1-aarch64.iso). The packaging script checks its hash. On Windows use PowerShell 7, a JDK with keytool, Android SDK platform 36, build-tools 37.0.0, NDK r28c and stable Rust.

~~~powershell
rustup target add aarch64-linux-android
./crates/android/package.ps1 -Stage $stage -Iso $iso -Sdk $sdk -Ndk $ndk
~~~

Pass local paths to the stage tree, ISO, SDK and NDK. The script writes the private APK to the ignored dist directory and verifies its signature and alignment. It stores a separate local testing key under the user's .android directory. Do not commit keys or payloads.

## Verification scope

Linux and macOS shared Rust tests can be run with the first command below. For the second, install qemu-img and qemu-system-aarch64 and set EMUPILOT_ARM_UEFI to the ARM firmware file. Optionally set EMUPILOT_QEMU_BIN to the executable directory. Setting EMUPILOT_TEST_ISO to the verified Alpine Standard image enables a keyboard login and serial confirmation. Use only the disposable Alpine live image for this test.

~~~sh
cargo test --locked -p emupilot-machine -p emupilot-tools-proto
cargo test --locked -p emupilot-machine local_arm64_machine -- --ignored --nocapture
~~~

The Linux test uses Linux QEMU binaries. APK signature checks, shared tests and cross-compilation cannot establish Android lifecycle, installation, guest execution or touch behavior. The Windows desktop and full engine remain the feature baseline. No non-Windows target has passed workstation parity checks.
