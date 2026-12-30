"""Build experimental Blood benchmark packages for native and cross-compiled platforms."""
import argparse
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "experimental"))
import diagnostics
import toolchain

TARGETS = {
    "macos-x64": ("x86_64-apple-darwin", "", ["blood", "space", "tools", "android", "winapp"], False),
    "windows-x64": (None, ".exe", ["winapp", "tools", "space", "android"], True),
    "windows-arm64": ("aarch64-pc-windows-msvc", ".exe", ["winapp", "tools", "space", "android"], False),
    "android-arm64": ("aarch64-linux-android", "", ["android", "space", "tools"], False),
}

OUTPUT_NAMES = {
    "blood": "blood-bench",
    "space": "emupilot-space",
    "tools": "emupilot-tools",
    "android": "emupilot-android",
    "winapp": "emupilot-winapp",
}


def build_package(compiler, pkg_dir, output, target, run_tests):
    cwd = ROOT / "experimental" / pkg_dir
    def run_stage(stage, *args):
        proc = subprocess.run([str(compiler), "--json", stage, *args], cwd=cwd, capture_output=True, text=True)
        try:
            import json
            if not proc.returncode and not proc.stderr and diagnostics.clean(stage, json.loads(proc.stdout)):
                print(f"[{pkg_dir}] Blood {stage} passed with zero diagnostics", flush=True)
                return
        except (ValueError, KeyError, TypeError, AttributeError):
            pass
        sys.exit(f"[{pkg_dir}] Blood {stage} failed\n{proc.stderr}{proc.stdout}")

    run_stage("check")
    run_stage("lint", "--dead")
    if run_tests:
        run_stage("test", "--release")
    build_args = ["--release", "-o", str(output)]
    if target:
        build_args = ["--target", target, *build_args]
    run_stage("build", *build_args)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("platform", choices=sorted(TARGETS))
    args = parser.parse_args()
    target, suffix, packages, run_tests = TARGETS[args.platform]
    out = ROOT / "target/experimental"
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        tool_dir = Path(tmp)
        version, digest = toolchain.install(tool_dir, ROOT / "target/blood-archives")
        compiler = tool_dir / ("blood.exe" if os.name == "nt" else "blood")
        (out / "toolchains.txt").write_text(
            f"{version}\nBlood archive SHA256 {digest}\nPlatform {args.platform} ({target or 'native'})\n",
            encoding="utf-8",
        )
        lic_dir = out / "blood-licenses"
        lic_dir.mkdir(exist_ok=True)
        for name in ("LICENSE", "THIRD-PARTY-NOTICES.md", "UNICODE-LICENSE.txt"):
            src = tool_dir / name
            if src.is_file():
                shutil.copyfile(src, lic_dir / name)
        for pkg in packages:
            out_bin = out / f"{OUTPUT_NAMES[pkg]}{suffix}"
            build_package(compiler, pkg, out_bin, target, run_tests)
        for doc in ("experimental/README.md", "experimental/STATUS.md", "LICENSE"):
            src = ROOT / doc
            if src.is_file():
                shutil.copyfile(src, out / src.name)


if __name__ == "__main__":
    main()
