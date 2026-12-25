#!/usr/bin/env bash
# The parts of release.yml that also work outside of GitHub Actions.
#   package-release.sh current                                 says the version in Cargo.toml
#   package-release.sh version preview|production              says which version comes next
#   package-release.sh package VERSION BUILDS LICENSES OUTPUT  makes the downloads from the artifacts of ci.yml
set -euo pipefail

current() {
    local current
    current=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
    if [[ ! "$current" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
        echo "The version '$current' in Cargo.toml is not of the form 1.2.3." >&2
        exit 1
    fi
    echo "$current"
}

version() {
    local current number=0 tag
    current=$(current)
    # A preview of a version comes before the version itself.
    if git rev-parse -q --verify "refs/tags/v$current" >/dev/null; then
        echo "$current has been released already. Raise the version in Cargo.toml first." >&2
        exit 1
    fi
    case "$1" in
        production) echo "version=$current" ;;
        preview)
            while read -r tag; do
                tag=${tag#"v$current-preview."}
                if [[ "$tag" =~ ^[0-9]+$ ]] && ((10#$tag > number)); then number=$((10#$tag)); fi
            done < <(git tag --list "v$current-preview.*")
            echo "version=$current-preview.$((number + 1))"
            ;;
        *) echo "Choose preview or production." >&2; exit 1 ;;
    esac
}

package() {
    local version=$1 builds=$2 licenses=$3 output work name folder entry arch system
    mkdir -p "$4"
    output=$(cd "$4" && pwd)
    work=$(mktemp -d)
    test -s "$licenses"
    for entry in windows-x86_64:x64 windows-arm64:arm64; do
        arch=${entry#*:}
        name="emupilot-workstation-$version-windows-$arch"
        folder="$work/$name"
        mkdir "$folder"
        # The app looks for the tools next to itself.
        cp "$builds/${entry%:*}/dist/emupilot-workstation-$arch.exe" "$folder/emupilot-workstation.exe"
        cp "$builds/${entry%:*}"/dist/emupilot-tools-{arm64,x64}.exe "$folder/"
        cp LICENSE THIRD_PARTY.md "$folder/"
        cp "$licenses" "$folder/LICENSES.txt"
        (cd "$work" && zip -q -r "$output/$name.zip" "$name")
    done
    for entry in ubuntu-24.04:linux-x64 ubuntu-24.04-arm:linux-arm64 macos-15-intel:macos-x64 macos-15:macos-arm64; do
        system=${entry#*:}
        name="emupilot-console-$version-$system"
        folder="$work/$name"
        mkdir "$folder"
        tar -xzf "$builds/console-${entry%:*}/emupilot-console.tar.gz" -C "$folder"
        test -x "$folder/emupilot-console"
        cp LICENSE THIRD_PARTY.md "$folder/"
        cp "$licenses" "$folder/LICENSES.txt"
        tar -czf "$output/$name.tar.gz" -C "$work" "$name"
    done
    # Signed with the release key, so it installs over the last release. Its licenses are inside, under assets.
    cp "$builds/android-arm64/emupilot.apk" "$output/emupilot-$version-android-arm64.apk"
    (cd "$output" && sha256sum -- *.zip *.tar.gz *.apk > SHA256SUMS)
    cat > "$output/NOTES.md" <<END
EmuPilot Workstation runs on Windows, Linux, macOS and Android. The desktop app is for Windows so far, and the console runs the machines and serves AI agents on Linux and macOS.

| System | Download |
| --- | --- |
| Windows, x64 | \`emupilot-workstation-$version-windows-x64.zip\` |
| Windows, ARM64 | \`emupilot-workstation-$version-windows-arm64.zip\` |
| Linux, console and MCP server for agents | \`emupilot-console-$version-linux-x64.tar.gz\` or \`linux-arm64\` |
| macOS, console and MCP server for agents | \`emupilot-console-$version-macos-arm64.tar.gz\` (Apple silicon) or \`macos-x64\` (Intel) |
| Android 9 or later, ARM64, preview | \`emupilot-$version-android-arm64.apk\` |

On Windows, Linux and macOS, QEMU is a separate download. The Android app brings its own QEMU and an Alpine Linux live image to try it with. The Linux builds need glibc 2.39 or later, as in Ubuntu 24.04 and Debian 13. The [README](https://github.com/Forrest-Technologies/emupilot-workstation/blob/v$version/README.md) has the installation steps.

These builds are not signed, so Windows and macOS may warn about them. \`SHA256SUMS\` has the checksums.

The Android app installs over the last release without losing its machines. Allow installing from your browser or file manager when Android asks. What it can do so far is in [its README](https://github.com/Forrest-Technologies/emupilot-workstation/blob/v$version/crates/android/README.md). It includes QEMU and other software under the GPL and other licenses, listed in \`assets/licenses\` inside the APK, built by [Termux](https://github.com/termux/termux-packages) from the sources linked in [packages.txt](https://github.com/Forrest-Technologies/emupilot-workstation/blob/v$version/crates/android/packages.txt).
END
    ls -l "$output"
}

"$@"
