"""Offline cloud image and installation comparisons for the POSIX benchmarks."""
import hashlib
import json
import os
import re
import shlex
import shutil
import subprocess
import tempfile
import uuid
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path


def _sources(guest, data):
    distro, cpu = guest.split("-")
    arch = "aarch64" if cpu == "arm64" else "x86_64"
    deb = "arm64" if cpu == "arm64" else "amd64"
    digest = (hashlib.sha512 if distro in ("debian", "alpine") else hashlib.sha256)(data).hexdigest()
    listings = {}
    if distro == "fedora":
        def release(version, processor):
            return dict(version=version, arch=processor, sha256=digest.upper(),
                        link=f"https://mirror.invalid/Fedora-Cloud-Base-Generic-{version}.{processor}.qcow2")

        releases = [release("9", arch), release("10", arch), release("11_Beta", arch), release("12", "other")]
        listings["https://fedoraproject.org/releases.json"] = json.dumps(releases)
        return listings, releases[1]["link"], digest

    if distro == "alpine":
        folder = "https://dl-cdn.alpinelinux.org/alpine/latest-stable/releases/cloud/"
        names = [f"alpine-{v}-{arch}-cloudinit-r0.qcow2" for v in ("3.9", "3.10", "3.11_rc1", "3.8")]
        listings[folder] = "".join(f'<a href="{name}">image</a>' for name in names)
        name = names[1]
        sums = name + ".sha512"
    elif distro == "debian":
        folder = "https://cloud.debian.org/images/cloud/trixie/latest/"
        name, sums = f"debian-13-generic-{deb}.qcow2", "SHA512SUMS"
    elif distro == "ubuntu":
        folder = "https://cloud-images.ubuntu.com/resolute/current/"
        name, sums = f"resolute-server-cloudimg-{deb}.img", "SHA256SUMS"
    elif distro == "rhel":
        folder = f"https://repo.almalinux.org/almalinux/10/cloud/{arch}/images/"
        name, sums = f"AlmaLinux-10-GenericCloud-latest.{arch}.qcow2", "CHECKSUM"
    elif distro == "opensuse":
        ports = "ports/aarch64/" if cpu == "arm64" else ""
        folder = f"https://download.opensuse.org/{ports}tumbleweed/appliances/"
        name = f"openSUSE-Tumbleweed-Minimal-VM.{arch}-Cloud.qcow2"
        sums = name + ".sha256"
    else:
        folder = "https://geo.mirror.pkgbuild.com/images/latest/"
        name = "Arch-Linux-x86_64-cloudimg.qcow2"
        sums = name + ".SHA256"
    listings[folder + sums] = (digest.upper() if distro == "arch" else
                               f"{'0' * len(digest)}  other.img\n{digest.upper()} *./{name}\n")
    return listings, folder + name, digest


# Only filenames in the downloader's working directory are valid output targets.
_CURL = r"""#!/bin/sh
set -eu
while [ "$#" -gt 0 ]; do
    case "$1" in
        --output) out=$2; shift 2 ;;
        --) shift; break ;;
        *) shift ;;
    esac
done
[ "$#" -eq 1 ] || exit 2
case "$out" in ""|*/*|.|..) exit 2 ;; esac
printf '%s\n' "$1" >> "$HOME/requests"
case "$1" in
"""


def _run(program, root, guest, data, expected, *, install=False, packed=False, offline=False, damaged=False, reuse=False, reset=None):
    listings, image, digest = _sources(guest, data)
    filename = f"{guest}-{digest[:16]}.qcow2"
    routes = {}
    if not offline:
        for i, (url, content) in enumerate(listings.items()):
            routes[url] = f"list{i}"
            (root / routes[url]).write_text(content)
        if not reuse:
            routes[image] = "image"
            (root / "image").write_bytes(data[:-1] + b"!" if damaged else data)
    curl = root / "bin" / "curl"
    cases = "".join(f'    {shlex.quote(url)}) /bin/cat "$HOME/{file}" > "$out" ;;\n'
                    for url, file in routes.items())
    if reset:
        # The first request drops after writing a prefix. The next rejects
        # resume. The third must be a clean transfer to the same destination.
        cases = f"""    {shlex.quote(image)})
        if [ ! -e "$HOME/attempt" ]; then
            printf '%s' "$out" > "$HOME/attempt"
            printf prefix > "$out"
            exit 18
        fi
        [ "$(/bin/cat "$HOME/attempt")" = "$out" ] || exit 2
        if [ ! -e "$HOME/reset" ]; then
            [ "$(/bin/cat "$out")" = prefix ] || exit 2
            : > "$HOME/reset"
            {"echo 416 >&2; exit 22" if reset == 416 else f"exit {reset}"}
        fi
        [ ! -e "$out" ] || exit 2
        /bin/cat "$HOME/image" > "$out" ;;
""" + cases
    curl.write_text(_CURL + cases + "    *) exit 7 ;;\nesac\n")
    curl.chmod(0o700)
    log = root / "requests"
    log.write_text("")
    mode = "cloud-packed" if packed else "cloud-install" if install else "cloud-cache"
    proc = subprocess.run([program, mode], input=guest.encode(), cwd=root, timeout=30, capture_output=True,
                          env={"HOME": str(root), "PATH": str(curl.parent), "TMPDIR": str(root)})
    result = "failed" if damaged or (offline and not expected) else filename
    phase = "offline" if offline else "damaged" if damaged else "reuse" if reuse else "download"
    context = f"{program.name} {guest} {mode} {phase}"
    if proc.returncode or proc.stderr or proc.stdout != (b"" if install else result.encode()):
        raise ValueError(f"{context} unexpected status or output")
    requests = [next(iter(listings))] if offline else list(routes)
    if reset:
        requests.extend([image, image])
    if log.read_text().splitlines() != requests:
        raise ValueError(f"{context} unexpected curl requests")
    if not (offline or damaged or reuse):
        expected.clear()
        expected[filename] = data
    files = root / ".images"
    if ({p.name for p in files.iterdir()} != set(expected) or
            any((files / name).read_bytes() != content for name, content in expected.items())):
        raise ValueError(f"{context} incorrect cache contents")


def _cache(program, guest):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "bin").mkdir()
        expected = {}
        first = bytes(range(256)) * 4096 + b"first"
        second = first + b" replacement"
        _run(program, root, guest, first, expected, offline=True)
        _run(program, root, guest, first, expected)
        _run(program, root, guest, first, expected, reuse=True)
        older = guest + "-ffffffffffffffff.qcow2"
        expected[older] = b"old"
        path = root / ".images" / older
        path.write_bytes(expected[older])
        os.utime(path, (1, 1))
        _run(program, root, guest, first, expected, offline=True)
        _run(program, root, guest, second, expected, damaged=True)
        _run(program, root, guest, second, expected)


def _seed(image):
    """Read the two one-entry VFAT names and follow their FAT12 or FAT16 chains."""
    def word(offset):
        return int.from_bytes(image[offset:offset + 2], "little")

    sector = word(11)
    cluster = sector * image[13]
    fat = sector * word(14)
    root = fat + sector * image[16] * word(22)
    data = root + (word(17) * 32 + sector - 1) // sector * sector
    count = (len(image) - data) // cluster
    small = count < 4085
    if image[510:512] != b"\x55\xaa" or image[43:54].rstrip() != b"CIDATA" or count >= 65525:
        raise ValueError("Invalid CIDATA boot sector")
    files = {}
    label = name = None
    seen = set()
    for offset in range(root, data, 32):
        entry = image[offset:offset + 32]
        if not entry[0]:
            break
        if entry[11] == 8:
            label = entry[:11].rstrip()
        elif entry[11] == 15 and entry[0] == 0x41:
            name = (entry[1:11] + entry[14:26] + entry[28:32]).decode("utf-16-le").split("\0")[0]
        else:
            if not name or name in files:
                raise ValueError("Invalid CIDATA file name")
            number = word(offset + 26)
            size = int.from_bytes(entry[28:], "little")
            content = bytearray()
            while len(content) < size:
                if number in seen or not 2 <= number < count + 2:
                    raise ValueError("Invalid CIDATA cluster chain")
                seen.add(number)
                start = data + (number - 2) * cluster
                content.extend(image[start:start + cluster])
                if small:
                    value = word(fat + 3 * number // 2)
                    number = value >> 4 if number % 2 else value & 0xfff
                else:
                    number = word(fat + 2 * number)
            if number < (0xff8 if small else 0xfff8):
                raise ValueError("Unterminated CIDATA file")
            files[name] = content[:size].decode()
            name = None
    if label != b"CIDATA" or set(files) != {"user-data", "meta-data"}:
        raise ValueError("Invalid CIDATA root directory")
    meta = re.fullmatch(r"instance-id: ([0-9a-f-]{36})\n", files["meta-data"])
    header, _, body = files["user-data"].partition("\n")
    if not meta or uuid.UUID(meta[1]).version != 4 or header != "#cloud-config":
        raise ValueError("Invalid cloud-init metadata or header")
    return uuid.UUID(meta[1]), json.loads(body)


def _install(program, guest, qemu, source, identifiers, packed):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "bin").mkdir()
        (root / "bin" / "qemu-img").symlink_to(qemu)
        _run(program, root, guest, source, {}, install=True, packed=packed)
        folder = root / "Cloud test"
        disk = folder / "Cloud test.qcow2"
        config = json.loads((folder / "Cloud test.ftvm").read_bytes())
        machine = uuid.UUID(config.pop("id"))
        for nic in config["nics"]:
            if not re.fullmatch("52:54:00(:[0-9a-f]{2}){3}", nic.pop("mac")):
                raise ValueError("Invalid cloud MAC")
        info = json.loads(subprocess.check_output([qemu, "info", "--output=json", disk], timeout=30))
        if info["format"] != "qcow2" or info["virtual-size"] != 2 << 30:
            raise ValueError("Expected a 2 GiB cloud disk")
        if packed:
            base = (folder / config["disks"][0]["compressed"]).read_bytes()
            if int.from_bytes(base[40:48], "little") != 16 << 20 or len(base) <= 8192:
                raise ValueError("Compressed cloud base lost its source size or data")
            if info.get("backing-filename") != f"nbd+unix:///{base[16:32].hex()}?socket=emupilot.sock":
                raise ValueError("Wrong compressed cloud overlay backing")
            (folder / "Cloud test.ftvm").rename(folder / "saved.ftvm")
            copy = root / "export.qcow2"
            request = "\0".join([machine.hex, config["disks"][0]["id"], str(copy)]).encode()
            proc = subprocess.run([program, "export"], input=request, cwd=folder, capture_output=True, timeout=30)
            if proc.returncode or proc.stdout or proc.stderr:
                raise ValueError(f"{program.name} could not export compressed install")
            original = root / "original.qcow2"
            original.write_bytes(source)
            subprocess.run([qemu, "compare", "-q", original, copy], check=True, timeout=30)
        else:
            if "backing-filename" in info:
                raise ValueError("Expected a standalone cloud disk")
            subprocess.run([qemu, "check", "-q", disk], timeout=30, check=True)
        instance, cloud = _seed((folder / "Cloud test-setup.img").read_bytes())
        for identifier in (machine, instance):
            if identifier.version != 4 or identifier in identifiers:
                raise ValueError("Invalid or repeated cloud UUID")
            identifiers.add(identifier)
        shell = "/bin/sh" if guest.startswith("alpine-") else "/bin/bash"
        user = cloud["users"][0]
        if "ssh_authorized_keys" in user:
            raise ValueError("Omit SSH keys when none are configured")
        if user["shell"] != shell or not user["plain_text_passwd"]:
            raise ValueError("Invalid cloud user settings")
        return config, cloud


def _resume(program, reset):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "bin").mkdir()
        _run(program, root, "ubuntu-arm64", b"replacement", {}, reset=reset)


def check_cloud(programs):
    """Exercise both benchmarks with isolated fake downloads and local qcow2 images."""
    if os.name != "posix":
        return
    guests = [f"{distro}-{cpu}" for distro in ("debian", "ubuntu", "fedora", "rhel", "opensuse", "alpine")
              for cpu in ("arm64", "x64")] + ["arch-x64"]
    with ThreadPoolExecutor(max_workers=4) as pool:
        checks = [pool.submit(_cache, program, guest) for program in programs for guest in guests]
        checks.extend(pool.submit(_resume, program, reset) for program in programs for reset in (33, 36, 416))
        for check in checks:
            check.result()
    qemu = shutil.which("qemu-img")
    if not qemu:
        return
    with tempfile.TemporaryDirectory() as tmp:
        disk = Path(tmp) / "source.qcow2"
        raw = Path(tmp) / "source.raw"
        with raw.open("wb") as stream:
            stream.truncate(16 << 20)
            stream.seek(131072)
            stream.write(bytes([55]) * 4096)
        subprocess.run([qemu, "convert", "-f", "raw", "-O", "qcow2", raw, disk], check=True, timeout=30)
        source = disk.read_bytes()
    identifiers = set()
    for guest in ("alpine-arm64", "debian-x64"):
        for packed in (False, True):
            rust, blood = [_install(program, guest, qemu, source, identifiers, packed) for program in programs]
            if rust != blood:
                raise ValueError(f"{guest} cloud machine or cloud-config mismatch (compressed={packed})")
