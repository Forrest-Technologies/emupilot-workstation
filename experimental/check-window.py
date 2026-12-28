"""Exercise the macOS Metal window using private, disposable library fixtures."""
import os
from pathlib import Path
import subprocess
import tempfile

BUILD = Path(__file__).resolve().parents[1] / "target/experimental"


def check_window():
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        library = root / "library"
        library.mkdir()
        source = root / "profiles"
        source.mkdir()
        subprocess.run([BUILD / "blood-bench", "create"], cwd=source, check=True, timeout=30)
        preview = root / "window.png"

        def render():
            preview.unlink(missing_ok=True)
            subprocess.run([BUILD / "emupilot-blood", "--headless-render", preview, "--frames", "3"],
                           cwd=root, env={**os.environ, "EMUPILOT_BLOOD_LIBRARY": str(library)},
                           check=True, timeout=30)
            return preview.read_bytes()

        empty = render()
        selected = library / "machine.ftvm"
        selected.symlink_to(source / "missing.ftvm")
        broken = render()
        selected.unlink()
        profile = source / "Windows 11 x64.ftvm"
        selected.symlink_to(profile)
        linked = render()
        selected.unlink()
        selected.write_bytes(profile.read_bytes())
        if render() != linked:
            raise ValueError("Linked and regular configurations rendered differently")
        selected.write_bytes((source / "Alpine Linux ARM64.ftvm").read_bytes())
        if len({empty, broken, linked, render()}) != 4:
            raise ValueError("Library view did not distinguish empty, broken and different saved machines")


if __name__ == "__main__":
    check_window()
    print("Blood library render checks passed")
