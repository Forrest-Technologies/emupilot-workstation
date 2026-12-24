#!/usr/bin/env bash
# The parts of release.yml that also work outside of GitHub Actions.
#   package-release.sh version [VERSION]                       checks VERSION, or finds the next preview
#   package-release.sh package VERSION BUILDS LICENSES OUTPUT  makes the downloads from the artifacts of ci.yml
set -euo pipefail

version() {
    local wanted=${1#v} current number tag
    current=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
    test -n "$current"
    if [[ -z "$wanted" ]]; then
        number=0
        while read -r tag; do
            tag=${tag#"v$current-preview."}
            if [[ "$tag" =~ ^[0-9]+$ ]] && ((10#$tag > number)); then number=$((10#$tag)); fi
        done < <(git tag --list "v$current-preview.*")
        wanted="$current-preview.$((number + 1))"
    fi
    if [[ ! "$wanted" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
        echo "'$wanted' is not a version." >&2
        exit 1
    fi
    if [[ "${wanted%%-*}" != "$current" ]]; then
        echo "Cargo.toml says $current, so $wanted would report the wrong version. Change it there first." >&2
        exit 1
    fi
    if git rev-parse -q --verify "refs/tags/v$wanted" >/dev/null; then
        echo "v$wanted has been released already." >&2
        exit 1
    fi
    echo "version=$wanted"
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
    (cd "$output" && sha256sum -- *.zip *.tar.gz > SHA256SUMS)
    cat > "$output/NOTES.md" <<END
| System | Download |
| --- | --- |
| Windows, x64 | \`emupilot-workstation-$version-windows-x64.zip\` |
| Windows, ARM64 | \`emupilot-workstation-$version-windows-arm64.zip\` |
| Linux, serial console only | \`emupilot-console-$version-linux-x64.tar.gz\` or \`linux-arm64\` |
| macOS, serial console only | \`emupilot-console-$version-macos-arm64.tar.gz\` (Apple silicon) or \`macos-x64\` (Intel) |

QEMU is a separate download. The [README](https://github.com/Forrest-Technologies/emupilot-workstation/blob/v$version/README.md) has the installation steps.

These builds are not signed, so Windows and macOS may warn about them. \`SHA256SUMS\` has the checksums.

The Android preview is not included. It has to be [built from source](https://github.com/Forrest-Technologies/emupilot-workstation/blob/v$version/crates/android/README.md).
END
    ls -l "$output"
}

"$@"
