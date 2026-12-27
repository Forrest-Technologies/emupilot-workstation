#!/usr/bin/env bash
# Collects the license texts of all libraries in the builds: licenses.sh OUT [cargo-about options]
# It fails when one has a license that licenses.toml does not name.
set -euo pipefail
out=$1
shift
name=cargo-about-0.9.3-x86_64-unknown-linux-musl
work=$(mktemp -d)
curl -fsSL --retry 3 "https://github.com/EmbarkStudios/cargo-about/releases/download/0.9.3/$name.tar.gz" -o "$work/about.tar.gz"
echo "3ad1e94ea1e63d69d1961f4fb15ccbbe9575d906111f96d2cb4dce6df48f71b4  $work/about.tar.gz" | sha256sum -c -
tar -xzf "$work/about.tar.gz" -C "$work"
"$work/$name/cargo-about" generate --locked --fail -c .github/licenses.toml "$@" -o "$out" .github/licenses.hbs
