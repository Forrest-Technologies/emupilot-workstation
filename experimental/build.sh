#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
out="$PWD/target/experimental"
mkdir -p "$out" target/reference
export PYTHONWARNINGS=error
tool=$(mktemp -d)
trap 'rm -rf "$tool"' EXIT
python3 experimental/toolchain.py "$tool" | tee "$out/toolchains.txt"
mkdir -p "$out/blood-licenses"
cp "$tool"/{LICENSE,THIRD-PARTY-NOTICES.md,UNICODE-LICENSE.txt} "$out/blood-licenses/"
rustc --version >> "$out/toolchains.txt"
git rev-parse HEAD >> "$out/toolchains.txt"
(
    cd experimental/blood
    python3 ../diagnostics.py "$tool/blood" "$out/blood-bench"
)
(
    cd experimental/space
    python3 ../diagnostics.py "$tool/blood" "$out/emupilot-space"
)
(
    cd experimental/tools
    python3 ../diagnostics.py "$tool/blood" "$out/emupilot-tools"
)
(
    cd experimental/android
    python3 ../diagnostics.py "$tool/blood" "$out/emupilot-android"
)
(
    cd experimental/winapp
    python3 ../diagnostics.py "$tool/blood" "$out/emupilot-winapp"
)
if [[ $(uname -s) == Darwin ]]; then
    bash experimental/build-window.sh "$tool" "$out"
fi
# Resolve the reference against the application lock without adding a workspace member.
python3 .github/check-cargo.py fetch --locked --target "$(rustc -vV | awk '/^host:/ {print $2}')"
cp experimental/reference.toml target/reference/Cargo.toml
# Mirror the current release profile, including LTO and symbol stripping.
awk '/^\[/{copy = ($0 == "[profile.release]")} copy' Cargo.toml > "$out/profile.toml"
cat "$out/profile.toml" >> target/reference/Cargo.toml
cp Cargo.lock target/reference/
python3 .github/check-cargo.py build --offline --manifest-path target/reference/Cargo.toml --release --target-dir target
cp target/release/rust-bench experimental/compare.py experimental/cloud_checks.py experimental/README.md LICENSE "$out/"
python3 "$out/compare.py" "$@" | tee "$out/results.json"
