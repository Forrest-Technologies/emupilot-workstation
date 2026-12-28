# Contributing

Use stable Rust with the MSVC toolchain for the Windows workspace. See [the Android app](crates/android/README.md) for the shared engine checks and ARM64 build. Keep Cargo.lock committed, and include tests with behavior changes.

~~~powershell
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo build --locked --workspace
cargo test --locked --workspace -- --test-threads=1
~~~

The hardware, atlas and extract tests of core boot only firmware, and are quick on their own:

~~~powershell
cargo test --locked -p emupilot-core --test hardware --test atlas --test extract
~~~

Run VM tests serially to limit peak guest memory. Some tests return early without QEMU or hardware acceleration. A green CI job alone cannot validate guest behavior.

For native UI changes, run these tests on an interactive Windows host with QEMU. Each process opens a private desktop. Use a disposable test environment. Keep raw captures outside the repository. Only add approved EmuPilot screenshots after checking them for personal paths, guest data and third-party artwork.

~~~powershell
$env:EMUPILOT_UI_SHOTS = Join-Path $env:TEMP emupilot-review
cargo test --locked -p emupilot-workstation ui_tests::ui_dialogs -- --ignored
cargo test --locked -p emupilot-workstation ui_tests::ui_new_vm_wizard -- --ignored
cargo test --locked -p emupilot-workstation ui_tests::ui_compressed_disks -- --ignored
cargo test --locked -p emupilot-workstation ui_inspector -- --ignored
~~~

For guest tests set EMUPILOT_UI_ISO to a verified Alpine Standard ARM64 ISO, then run ui_running_guest, ui_input and ui_tools_and_unity individually with the same command. Without the variable those tests return early.

## Linux and macOS

~~~sh
cargo test --locked -p emupilot-machine -p emupilot-tools-proto
cargo test --locked -p emupilot-core --lib --test local_host
cargo test --locked -p emupilot-core --test compressed -- --test-threads=1
cargo test --locked -p emupilot-core --test hardware --test atlas --test extract -- --test-threads=1
cargo test --locked -p emupilot-mcp --lib --test http
cargo run --locked -p emupilot-core --example emupilot-console -- --help
~~~

The hardware, atlas and extract tests require QEMU for x86_64 and ARM64 together with its edk2 firmware files, which the packages of Ubuntu leave out. Homebrew has them.

The compressed tests require qemu-img and qemu-io, and skip without them. Set EMUPILOT_DISK_SERVER to the absolute path of the built console to run them with the disk server as a process of its own, as the app does.

The local_host boot tests require QEMU and verified guest media. See the [integration instructions](crates/android/README.md) for the environment variables. CI exercises BIOS boot on Linux x86_64. Android CI builds a package signed with a throwaway key and verifies the signature, alignment, and the programs in it. Releases sign it with the release key instead. Testing the touch interface still requires a device.

## Android

The spaces of the Android app run on any ARM64 Linux, so they are tested there: on a computer or a board, in a virtual machine, or in WSL on Windows for ARM64. The tests of the app start the helper, so build it first.

~~~sh
cargo clippy --locked -p emupilot-space -p emupilot-android --all-targets -- -D warnings
cargo build --locked -p emupilot-space
cargo test --locked -p emupilot-space -p emupilot-android
~~~

Everywhere else, `cargo test -p emupilot-android` runs what does not need them. The helper is also useful by itself: `emupilot-space --shelf FOLDER new alpine`, then `emupilot-space --shelf FOLDER run alpine`. Code that is only for Android is checked with its target and the NDK, as the job android-native in [ci.yml](.github/workflows/ci.yml) does. The [Android README](crates/android/README.md) says how to make the package, and [docs/ANDROID.md](docs/ANDROID.md) how the parts work together.

## Releases

Open pull requests against `develop`. Releases happen by themselves:

- **A merge to develop** publishes the next preview of the version in Cargo.toml, such as v0.1.0-preview.2.
- **A merge of develop to main** releases that version itself, such as v0.1.0, and marks it as the latest. Raise the version in Cargo.toml on develop afterwards, and run `cargo update --workspace` for Cargo.lock. Until then, merges to main are built and tested but not released again.

The [Release workflow](https://github.com/Forrest-Technologies/emupilot-workstation/actions/workflows/release.yml) can also be run by hand: a preview from develop or main, or a production release from main. `gh workflow run release.yml --ref develop -f kind=preview` does the same from a terminal. The workflow runs all of CI, and publishes the Windows app and the consoles for Linux and macOS only if everything passed.

The Windows builds contain their version (EMUPILOT_RELEASE), which turns on [updates](crates/core/src/update.rs). The app takes an update from the ZIP file of a release, after comparing it with the SHA-256 digest that GitHub lists. Whoever can publish a release can therefore change the app of every user, so protect that permission.

Releases also contain the Android APK, signed with the release key in the secrets ANDROID_RELEASE_KEYSTORE (a base64 PKCS12 file with the key "release") and ANDROID_RELEASE_KEYSTORE_PASSWORD. Android installs an update only if it is signed with the same key, so keep a copy of that key outside GitHub. Its versionCode comes from the version: 1.2.3-preview.4 is 1020304 and 1.2.3 is 1020399. The APK contains [software with other licenses](THIRD_PARTY.md).

## Workspace

| Crate | Responsibility |
| --- | --- |
| app | Desktop, console, native dialogs, approval prompts and stdio entry point |
| core | Shared VM lifecycle, storage orchestration, host adapters and Windows hardware services |
| machine | Shared VM model, QEMU command planning, local protocols, display, image tools and permissions |
| android | Android app: terminals, spaces, rights, the hardware of the device, and the console of machines |
| space | Linux systems next to Android, and the helper that starts and follows their programs |
| mcp | Protocol negotiation, tools, and the transports over stdio and HTTP |
| tools | Windows guest companion |
| tools-proto | Guest communication contract |
| winkit | Windows integration utilities |

Keep the guest wire format, persisted VM identifiers and MCP tool contracts stable. Document any compatibility change and test both sides. Include the host architecture, QEMU version, reproduction steps and verification limits in pull requests.

## Experimental Blood parity

Before opening any PR, run `bash experimental/pre-pr.sh origin/develop` with the actual target ref.
Review `target/experimental/GAPS.md` and summarize missing coverage, test results and release impact in the PR.
Review Rust changes against the [parallel benchmark implementation](experimental/README.md#keep-the-port-current).
Update affected Blood behavior and comparisons in the same PR. Keep the Rust application independent of Blood.

## Toolchains and diagnostics

Use rolling stable Rust and the latest published Blood release. Keep Cargo's
compatible version ranges. For a crate below 1.0 the first nonzero component
sets the compatibility boundary. Keep Cargo.lock for repeatable builds and
review dependency updates with the same checks as source changes.

All repository code must build, lint and test with zero diagnostics, including
advice and warnings. Fix the cause before submitting. Ordinary progress and
test summaries are expected. Every Rust crate inherits the workspace lints.
Run the experimental checks even when only Rust changed.
