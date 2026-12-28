"""Exercise the macOS Metal window using private, disposable library fixtures."""
import os
from pathlib import Path
import struct
import subprocess
import tempfile

BUILD = Path(__file__).resolve().parents[1] / "target/experimental"


def check_geometry(preview, width, height):
    """Match desktop workspace_geometry in logical points, ignoring glyph rasterization."""
    bitmap = preview.with_suffix(".bmp")
    subprocess.run(["/usr/bin/sips", "-s", "format", "bmp", preview, "--out", bitmap],
                   check=True, timeout=15, stdout=subprocess.DEVNULL)
    data = bitmap.read_bytes()
    offset = struct.unpack_from("<I", data, 10)[0]
    w, h, planes, bits = struct.unpack_from("<iiHH", data, 18)
    scale = w // width
    if (scale < 1 or w != scale * width or abs(h) != scale * height
            or planes != 1 or bits not in (24, 32)):
        raise ValueError(f"Unexpected render dimensions or pixel format {w}x{h} {bits}bpp")
    stride = (w * bits + 31) // 32 * 4

    def sample(x, y):
        row = y * scale if h < 0 else h - 1 - y * scale
        start = offset + row * stride + x * scale * (bits // 8)
        return data[start:start + 3]

    panel, tabs, status = width - 230, height - 66, height - 34
    background = sample(100, 40)
    bar = sample(width - 10, 10)
    strip = sample(100, tabs + 8)
    library = sample(width - 10, 150)
    if len({background, bar, strip, library}) != 4:
        raise ValueError("Workstation panes are indistinguishable")
    for x, y, expected in [(width - 10, 33, bar), (width - 10, 34, background),
                           (panel - 6, tabs, strip),
                           (100, status - 1, strip), (100, status, bar),
                           (panel - 1, tabs + 8, strip), (panel, tabs + 8, library),
                           (panel + 20, 113, background), (panel + 20, 114, library),
                           (panel + 20, status - 1, library), (panel + 20, status, bar)]:
        if sample(x, y) != expected:
            raise ValueError(f"Chrome shifted at {x},{y} in {width}x{height}")

    if sample(panel - 6, tabs - 1) == strip:
        raise ValueError("Tab strip extends into the workspace")
    left = (panel - 600) // 2
    for index in range(4):
        top = round(115 + (height - 116) * 0.08) + index * 78
        x = max(24, left + 10)
        if sample(x, top - 2) != background or sample(x, top + 2) == background:
            raise ValueError(f"Card {index} top shifted at {width}x{height}")
        if top + 75 < tabs and (sample(x, top + 71) == background or sample(x, top + 75) != background):
            raise ValueError(f"Card {index} height changed")
        if left > 0:
            for dx, outside in [(-1, True), (0, False), (599, False), (600, True)]:
                if (sample(left + dx, top + 36) == background) != outside:
                    raise ValueError(f"Card {index} horizontal bounds changed")


def check_window():
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        library = root / "library"
        library.mkdir()
        source = root / "profiles"
        source.mkdir()
        subprocess.run([BUILD / "blood-bench", "create"], cwd=source, check=True, timeout=30)
        preview = root / "window.png"

        def render(minimum=False):
            preview.unlink(missing_ok=True)
            subprocess.run([BUILD / "emupilot-blood", "--headless-render", preview, "--frames", "3"],
                           cwd=root, env={**os.environ, "EMUPILOT_BLOOD_LIBRARY": str(library),
                                          "EMUPILOT_BLOOD_MINIMUM": "1" if minimum else "0"},
                           check=True, timeout=30)
            return preview.read_bytes()

        render(True)
        check_geometry(preview, 680, 460)
        empty = render()
        check_geometry(preview, 1180, 780)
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
    print("Blood workspace geometry and library render checks passed")
