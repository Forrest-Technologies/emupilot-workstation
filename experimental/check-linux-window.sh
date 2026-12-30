#!/usr/bin/env bash
# Run only the experimental workstation in a disposable Linux graphics environment.
set -euo pipefail
cd "$(dirname "$0")/.."
COPYFILE_DISABLE=1 tar --format ustar -cf - Cargo.toml experimental/{blood,workstation,build-window.sh,check-window.py,toolchain.py,diagnostics.py,linux-window.sh} target/experimental/{blood-bench,toolchains.txt} |
    docker run --rm -i ${GITHUB_TOKEN:+-e GITHUB_TOKEN} ${GH_TOKEN:+-e GH_TOKEN} -v "$PWD/target/experimental:/out" --workdir /work debian:unstable-slim bash -ec 'tar -xf -; bash experimental/linux-window.sh --container'
