# Third-party software and provenance

EmuPilot Workstation is maintained by Forrest Technologies. Its Rust workspace comes from the company’s ForTech Virt Rust worktree. The project owner selected Apache-2.0 for the source in this repository. See [LICENSE](LICENSE). The old workspace manifest used a proprietary identifier. No old repository history, compiled assets or alternative application sources are included.

The application icon and vector flight mark were drawn for EmuPilot. Control glyphs are drawn from the project’s Rust path definitions. Segoe UI and Consolas are requested from Windows. No font files, stock imagery, vendor logos or third-party screenshots are distributed.

## Runtime dependencies

- [QEMU licensing](https://www.qemu.org/docs/master/about/license.html) covers the separate QEMU programs. QEMU is GPL version 2 with component-specific terms. EmuPilot invokes locally installed executables and communicates over protocols including QMP. This source tree and its Windows build script do not redistribute QEMU, firmware or QEMU libraries.
- Windows guest drivers are obtained separately from the [virtio-win project](https://github.com/virtio-win/virtio-win-pkg-scripts). Users supply their own guest operating systems and installation media. Names of other products and formats identify interoperability.
- Before distributing a bundle containing third-party binaries, review the exact builds, preserve applicable notices, and fulfill corresponding source obligations where required. This repository does not provide a redistribution package for those components.

The [Android app](crates/android/README.md) contains separately licensed Termux binaries, among them QEMU (GPL version 2), QEMU firmware, the DejaVu fonts and Alpine media. The [package manifest](crates/android/packages.txt) records their pinned hashes and upstream projects, and the [Termux package recipes](https://github.com/termux/termux-packages) show how each was built. Their license texts are inside the APK under assets/licenses, with those of the Rust libraries in rust-libraries.txt, and the APK of every release is published with the release. The Linux systems that somebody installs as spaces are downloaded by the app from their registries, are not part of it, and have licenses of their own.

## Rust dependencies

Cargo.lock pins the dependency graph. Run the following from PowerShell to inspect the resolved packages, including conditional targets.

~~~powershell
(cargo metadata --locked --format-version 1 | ConvertFrom-Json).packages |
    Sort-Object name,version | Select-Object name,version,license,license_file,repository
~~~

The graph has 240 external package versions. Each declares a permissive license or an available permissive option. Keep the applicable notices, including Unicode terms, when distributing binaries. Data that is found in a guest's memory is decompressed by flate2 (MIT or Apache-2.0), lz4_flex (MIT), lzma-rust2 (Apache-2.0) and ruzstd (MIT), x86 instructions are read by iced-x86 (MIT), and ARM instructions by yaxpeax-arm (0BSD) and disarm64 (MIT or Unlicense). lz4_flex and ruzstd bring twox-hash (MIT). The Android app downloads images with ureq (MIT or Apache-2.0), rustls (Apache-2.0, ISC or MIT) and ring (Apache-2.0 and ISC), unpacks them with tar (MIT or Apache-2.0), and trusts the certificate authorities in webpki-roots, whose list has the CDLA-Permissive-2.0. Its terminal is alacritty_terminal (Apache-2.0), and it looks after windows of X11 programs with x11rb (MIT or Apache-2.0). Review the exact target graph and include the selected license texts before publishing binary packages. The project license does not replace dependency licenses. The downloads of a release contain these texts as LICENSES.txt, which [cargo-about](https://github.com/EmbarkStudios/cargo-about) collects with the settings in [.github/licenses.toml](.github/licenses.toml).
