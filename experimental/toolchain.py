"""Resolve the upstream release on every build. Never reuse an older compiler on failure."""
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import tempfile
import tarfile
import zipfile
from pathlib import Path

REPO = "anomalyco/blood"
HOSTS = {("Linux", "x86_64"): "linux-x86_64", ("Linux", "aarch64"): "linux-arm64",
         ("Darwin", "arm64"): "macos-arm64", ("Windows", "AMD64"): "windows-x86_64",
         ("Windows", "x86_64"): "windows-x86_64"}


def fetch(url, dest):
    timeout = "300" if url.endswith("/latest") else "1200"
    cmd = ["curl", "--proto", "=https", "--proto-redir", "=https", "--http1.1", "-fsSL",
           "--retry", "5", "--retry-all-errors", "--retry-delay", "5", "--max-time", timeout]
    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN")
    if token and url.startswith("https://api.github.com/"):
        cmd.extend(["-H", f"Authorization: Bearer {token}"])
    cmd.extend(["-o", dest, url])
    subprocess.run(cmd, check=True)


def asset(release, host):
    tag = release["tag_name"]
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag) or release["draft"] or release["prerelease"]:
        raise ValueError("Unexpected Blood release metadata")
    ext = "zip" if host.startswith("windows-") else "tar.gz"
    name = f"blood-{tag[1:]}-{host}.{ext}"
    archive, = [item for item in release["assets"] if item["name"] == name]
    digest = archive["digest"]
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        raise ValueError("Missing or malformed Blood release checksum")
    return tag, name, digest[7:]


def matches(archive, expected):
    digest = hashlib.sha256()
    with archive.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest() == expected


def verified_archive(directory, cache=None):
    host = HOSTS[platform.system(), platform.machine()]
    metadata = directory / "latest.json"
    fetch(f"https://api.github.com/repos/{REPO}/releases/latest", metadata)
    tag, name, expected = asset(json.loads(metadata.read_bytes()), host)
    archive = directory / name
    ext = "zip" if name.endswith(".zip") else "tar.gz"
    if cache is not None:
        cached = cache / f"{expected}.{ext}"
        if cached.is_file():
            # Hash the exact private copy that will be unpacked.
            shutil.copyfile(cached, archive)
            if matches(archive, expected):
                return tag, archive, expected
    fetch(f"https://github.com/{REPO}/releases/download/{tag}/{name}", archive)
    if not matches(archive, expected):
        raise ValueError("Blood archive checksum mismatch")
    if cache is not None:
        cache.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=cache) as staging:
            verified = Path(staging) / name
            shutil.copyfile(archive, verified)
            verified.replace(cached)
    return tag, archive, expected


def _extract_zip(archive, directory):
    root = directory.resolve()
    with zipfile.ZipFile(archive) as bundle:
        for info in bundle.infolist():
            mode = (info.external_attr >> 16) & 0o170000
            if mode == 0o120000:
                raise ValueError("Unexpected Blood archive symlink")
            target = (root / info.filename).resolve()
            if root != target and root not in target.parents:
                raise ValueError("Unexpected Blood archive path")
            if info.is_dir():
                target.mkdir(parents=True, exist_ok=True)
            else:
                target.parent.mkdir(parents=True, exist_ok=True)
                with bundle.open(info) as src, target.open("wb") as dst:
                    shutil.copyfileobj(src, dst)


def find_binary(directory, windows=None):
    is_win = (os.name == "nt") if windows is None else windows
    names = ("bin/blood.exe", "blood.exe") if is_win else ("blood", "bin/blood")
    for rel in names:
        candidate = directory / rel
        if candidate.is_file():
            return candidate
    raise FileNotFoundError(f"Blood compiler binary not found under {directory}")


def install(directory, cache=None):
    tag, archive, expected = verified_archive(directory, cache)
    if archive.name.endswith(".zip"):
        _extract_zip(archive, directory)
        binary = find_binary(directory, windows=True)
    else:
        with tarfile.open(archive) as bundle:
            for member in bundle:
                if not (member.isfile() or member.isdir()):
                    raise ValueError("Unexpected Blood archive member")
                bundle.extract(member, directory, filter="data")
        binary = find_binary(directory, windows=False)
    version = subprocess.check_output([str(binary), "--version"], text=True)
    if version.split()[:2] != ["blood", tag[1:]]:
        raise ValueError("Blood binary does not match latest release")
    return version.strip(), expected


if __name__ == "__main__":
    import sys
    directory = Path(sys.argv[1])
    version, digest = install(directory, Path("target/blood-archives"))
    print(version)
    print(f"Blood archive SHA256 {digest}")
