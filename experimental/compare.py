"""Run identical byte streams through the two release binaries."""
import argparse
import filecmp
import base64
import hashlib
import json
import os
import platform
import random
import re
import select
import shutil
import socket
import statistics
import struct
import subprocess
import sys
import tarfile
import tempfile
import time
import uuid
import zlib
from pathlib import Path

sys.dont_write_bytecode = True
from cloud_checks import check_cloud

ROOT = Path(__file__).resolve().parent
PROGRAMS = [ROOT / "rust-bench", ROOT / "blood-bench"]


def run(program, mode, data, cwd):
    start = time.perf_counter_ns()
    proc = subprocess.run([program, mode], input=data, cwd=cwd, capture_output=True, check=True, timeout=60)
    elapsed = time.perf_counter_ns() - start
    return (proc.stdout, proc.stderr), elapsed


def compare(mode, data, samples=0, cwd=None):
    expected, _ = run(PROGRAMS[0], mode, data, cwd)
    times = {p.name: [] for p in PROGRAMS}
    for i in range(samples + 1):
        for program in PROGRAMS[::(-1 if i % 2 else 1)]:
            result, elapsed = run(program, mode, data, cwd)
            if result != expected:
                raise ValueError(f"{mode} mismatch on {len(data)} bytes: "
                                 f"{str(expected)[:150]} vs {str(result)[:150]}")
            if i:
                times[program.name].append(elapsed)
    if samples:
        return {name: statistics.median(ns) / 1e6 for name, ns in times.items()}


def disc(joliet):
    image = bytearray(25 * 2048)

    def record(at, name, sector, length, directory=False):
        size = (34 + len(name)) & ~1
        image[at] = size
        image[at + 2:at + 6] = sector.to_bytes(4, "little")
        image[at + 10:at + 14] = length.to_bytes(4, "little")
        image[at + 25] = 2 if directory else 0
        image[at + 32] = len(name)
        image[at + 33:at + 33 + len(name)] = name
        return at + size

    for sector, kind in [(16, 1), (17, 2 if joliet else 255), (18, 255)]:
        pos = sector * 2048
        image[pos:pos + 6] = bytes([kind]) + b"CD001"
        image[pos + 40:pos + 72] = b"Ubuntu ARM64".ljust(32)
        if kind == 2:
            image[pos + 88:pos + 91] = b"%/E"
        record(pos + 156, bytes([0]), 21 if kind == 2 else 20, 2048, True)
    root = 21 if joliet else 20
    codec = "utf-16-be" if joliet else "utf-8"
    at = record(root * 2048, bytes([0]), root, 2048, True)
    at = record(at, bytes([1]), root, 2048, True)
    at = record(at, "Drivers".encode(codec), 22, 4096, True)
    record(at, "README.;1".encode(codec), 24, 4)
    record(22 * 2048, "Driver File.inf;1".encode(codec), 24, 8)
    record(23 * 2048, "测试😀.bin;2".encode(codec), 24, 256)
    image[24 * 2048:24 * 2048 + 256] = bytes(range(256))
    return image


def compare_discs():
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "media.iso"
        for joliet in [True, False]:
            image = disc(joliet)
            path.write_bytes(image)
            root = (21 if joliet else 20) * 2048
            assert image[root + 32:root + 34] == bytes([1, 0])
            assert image[root + 66:root + 68] == bytes([1, 1])
            for program in PROGRAMS:
                listing, _ = run(program, "iso", b"", tmp)
                if listing != (b"Ubuntu ARM64\nREADME|AAECAw==\n", b""):
                    raise ValueError(f"Unexpected root directory: {listing}")
            for folder in [b"", b"/DRIVERS/", b"missing", b"README/child"]:
                compare("iso", folder, cwd=tmp)
            with path.open("r+b") as file:
                file.truncate(5 << 30)
            compare("iso", b"drivers", cwd=tmp)
            for damaged in [image[:-2048], image[:300], b""]:
                path.write_bytes(damaged)
                compare("iso", b"drivers", cwd=tmp)
            image[22 * 2048 + 10:22 * 2048 + 14] = (2**32 - 1).to_bytes(4, "little")
            path.write_bytes(image)
            compare("iso", b"drivers", cwd=tmp)


def compare_packed_index():
    """Exercise both generations and sparse index reconstruction without a running server."""
    with tempfile.TemporaryDirectory() as path:
        root = Path(path)
        base = root / "Custom VM.brimg"
        identity = bytes(range(16))
        block = 131072

        def slot(generation, index=b"", size=2 << 30, version=1, offset=8200):
            header = struct.pack("<8sII16sQQQQI8x", b"EPBRDISK", version, block, identity,
                                 generation, size, offset, len(index), zlib.crc32(index))
            return header + struct.pack("<I", zlib.crc32(header)) + bytes(4096 - 80)

        def check(first, second, index=b"", live=None, size=2 << 30):
            base.write_bytes(first + second + b"contents" + index)
            compare("packed-info", b"", cwd=root)
            expected = b"invalid" if live is None else f"{identity.hex()} {size} {live}".encode()
            if run(PROGRAMS[1], "packed-info", b"", root)[0] != (expected, b""):
                raise ValueError("Unexpected compressed disk metadata")

        def record(number, offset=8192, length=4):
            return struct.pack("<QQII", number, offset, length, 0)

        empty = bytes(4096)
        one = slot(1)
        index = record(0) + record(16383) + record(0, 8193, 3)
        two = slot(2, index)
        check(one, empty, live=8192)
        check(empty, two, index, 8192 + len(index) + 7)
        check(one, two, index, 8192 + len(index) + 7)
        check(two, one, index, 8192 + len(index) + 7)
        check(one, two[:75] + bytes(4021), live=8192)
        check(one, slot(1, index), index, 8192)
        check(one, slot(0, version=2))
        check(empty, empty)
        check(one, two, bytes(len(index)))
        check(one, two, index[:-1])
        check(one, slot(2, offset=2**64 - 1))
        check(one, slot(2, size=(32 << 40) + 1))
        for broken in [b"x", record(16384), record(0, 8191), record(0, 8192, 0),
                       record(0, 8192, block + 1), record(0, 2**64 - 1)]:
            check(one, slot(2, broken), broken)
        large = b"".join(record(i) for i in range(4096)) + record(0, 8193, 3)
        check(one, slot(2, large), large, 8192 + len(large) + 4095 * 4 + 3)

        def check_block(payload, expected=None, corrupt=False):
            index = struct.pack("<QQII", 0, 8192, len(payload), zlib.crc32(payload) ^ corrupt) if payload else b""
            base.write_bytes(empty + slot(2, index, offset=8192 + len(payload)) + payload + index)
            compare("packed-block", b"", cwd=root)
            output = b"invalid" if expected is None else expected.hex().encode()
            if run(PROGRAMS[1], "packed-block", b"", root)[0] != (output, b""):
                raise ValueError("Unexpected packed block contents")

        # Independent Brotli streams generated with a window of 18 bits.
        pattern = bytes(range(16)) * 8192
        stream = bytes.fromhex("53ffff01003e80d3c48331a87a1f00482c6a1e593d7b0f")
        check_block(b"", bytes(block))
        check_block(pattern, pattern)
        check_block(stream, pattern)
        check_block(stream, corrupt=True)
        check_block(pattern, corrupt=True)
        check_block(stream[:8])
        check_block(bytes.fromhex("53feff010002201e0b04f73e00"))  # 131071 bytes
        check_block(bytes.fromhex("530000020002201e0b44f73e00"))  # 131073 bytes
        check_block(bytes([17]) + stream)
        check_block(bytes([7]) + stream)


def compare_drafts():
    for mode in ("draft", "packed"):
        configs = []
        for program in PROGRAMS:
            with tempfile.TemporaryDirectory() as directory:
                if run(program, mode, b"", directory)[0] != (b"", b""):
                    raise ValueError(f"{program.name} emitted diagnostics for {mode}")
                vm = Path(directory) / "Custom VM"
                raw = (vm / "Custom VM.ftvm").read_bytes()
                if run(PROGRAMS[0], "problems", raw, vm)[0] != (b"", b""):
                    raise ValueError(f"Rust rejected {mode} configuration")
                config = json.loads(raw)
                if uuid.UUID(config.pop("id")).version != 4:
                    raise ValueError("Invalid draft machine ID")
                for nic in config["nics"]:
                    if not re.fullmatch("52:54:00(:[0-9a-f]{2}){3}", nic.pop("mac")):
                        raise ValueError("Invalid draft MAC")
                configs.append(config)
                if mode == "packed":
                    compare("packed-info", b"", cwd=vm)
                    if run(PROGRAMS[0], "read-packed", b"", vm)[0] != (b"", b""):
                        raise ValueError("Packed disk failed the Rust server and QEMU read check")
                else:
                    subprocess.run(["qemu-img", "check", "-q", "Custom VM.qcow2"],
                                   cwd=vm, check=True, timeout=30)
                if program == PROGRAMS[1]:
                    before = {p.name: p.read_bytes() for p in vm.iterdir() if p.is_file()}
                    if run(program, mode, b"", directory)[0] != (b"Choose a new name. That folder already exists.", b""):
                        raise ValueError("Creation allowed an occupied folder")
                    if before != {p.name: p.read_bytes() for p in vm.iterdir() if p.is_file()}:
                        raise ValueError("Creation modified an occupied folder")
        if configs[0] != configs[1]:
            raise ValueError(f"Edited draft differed for {mode}: {configs}")
        with tempfile.TemporaryDirectory() as directory:
            failed = subprocess.run([PROGRAMS[1], mode], cwd=directory, env={**os.environ, "PATH": directory},
                                    capture_output=True, timeout=30)
            if not failed.returncode or os.listdir(directory):
                raise ValueError(f"{mode} did not roll back after qemu-img failure")


        if os.name == "posix":
            with tempfile.TemporaryDirectory() as tmp:
                folder = Path(tmp) / "machines"
                folder.mkdir()
                tool = Path(tmp) / "qemu-img"
                tool.write_text('#!/bin/sh\nset -eu\nif [ "$1" = "--version" ]; then echo "qemu-img version 9.2"; exit 0; fi\nfor arg do case "$arg" in *.qcow2) printf partial > "$arg" && printf attempted > ../attempted;; esac; done\nexit 1\n')
                tool.chmod(0o700)
                failed = subprocess.run([PROGRAMS[1], mode], cwd=folder, env={**os.environ, "PATH": tmp},
                                        capture_output=True, timeout=30)
                if not failed.returncode or not (Path(tmp) / "attempted").exists() or os.listdir(folder):
                    raise ValueError(f"{mode} left files after a partial qemu-img write")


def agent_sync(conn, stream, command="guest-ping"):
    if stream.read(1) != b"\xff":
        raise ValueError("Missing sync delimiter")
    sync = json.loads(stream.readline(4096))
    token = sync["arguments"]["id"]
    if sync != {"execute": "guest-sync-delimited", "arguments": {"id": token}} or not 0 <= token < 2**32:
        raise ValueError("Invalid sync request")
    conn.sendall(b'partial\xff{"return":-1}\n\xff{"ret')
    time.sleep(0.005)
    conn.sendall(b'urn":' + str(token).encode() + b'}\n')
    if json.loads(stream.readline(4096)) != {"execute": command}:
        raise ValueError(f"Missing agent command {command}")


def power_exchange(program, channel, mode, case="ok"):
    # Both binaries use relative paths. Keep sockaddr_un short even on macOS.
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp, socket.socket(socket.AF_UNIX) as server:
        server.bind(str(Path(tmp) / "guest.sock"))
        server.listen(2)
        server.settimeout(8)
        with subprocess.Popen([program, channel], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, cwd=tmp) as proc:
            try:
                proc.stdin.write(mode.encode())
                proc.stdin.close()
                proc.stdin = None
                conn, _ = server.accept()
                with conn, conn.makefile("rb") as stream:
                    conn.settimeout(8)
                    if channel == "tools":
                        frame = stream.read(4096)
                        if (frame[:4] != b"\xf1FTV" or int.from_bytes(frame[4:8], "little") != len(frame) - 12
                                or frame[8:12] != bytes(4) or json.loads(frame[12:]) !=
                                {"type": "shutdown", "reboot": mode == "reboot"}):
                            raise ValueError("Invalid EmuPilot Tools shutdown frame")
                        request = frame
                    else:
                        agent_sync(conn, stream)
                        if case != "timeout":
                            conn.sendall({"ok": b'{"return":{}}\n', "invalid": b'{"return":{} }broken\n',
                                          "error": b'{"error":{"desc":"refused"}}\n'}[case])
                        request = stream.readline(4096)
                        # Rust reconnects after ping. Blood retains the synchronized socket.
                        if case == "ok" and program == PROGRAMS[0]:
                            if request:
                                raise ValueError("Rust guest agent connection behavior changed")
                            second, _ = server.accept()
                            with second, second.makefile("rb") as reader:
                                second.settimeout(8)
                                request = reader.readline(4096)
                        if case == "ok":
                            request = json.loads(request)
                            if request != {"execute": "guest-shutdown", "arguments": {"mode": mode}}:
                                raise ValueError("Invalid guest power request")
                        elif request:
                            raise ValueError(f"Agent received a power command after {case}")
                output = proc.communicate(timeout=8)
                if proc.returncode or output != (b"sent" if case == "ok" else b"unavailable", b""):
                    raise ValueError(f"{program.name} unexpected {channel} result for {case}: {output}")
                return request
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()


def agent_addresses(program, interfaces):
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp, socket.socket(socket.AF_UNIX) as server:
        server.bind(str(Path(tmp) / "guest.sock"))
        server.listen(1)
        server.settimeout(8)
        with subprocess.Popen([program, "agent-addresses"], cwd=tmp, stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            try:
                conn, _ = server.accept()
                with conn, conn.makefile("rb") as stream:
                    conn.settimeout(8)
                    agent_sync(conn, stream, "guest-network-get-interfaces")
                    data = json.dumps({"return": interfaces}).encode() + b"\n"
                    conn.sendall(data[:-2])
                    time.sleep(0.005)
                    conn.sendall(data[-2:])
                output, errors = proc.communicate(timeout=8)
                if proc.returncode or errors:
                    raise ValueError(f"{program.name} failed to read agent interfaces")
                return json.loads(output)
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()


def compare_agent_policy():
    for interfaces in [
        [], [None, {}, {"ip-addresses": 2}, {"ip-addresses": [None, {"ip-address": 42}]}],
        [{"ip-addresses": [{"ip-address": ip} for ip in group]} for group in
         [["::1", "10.0.2.15", "fe80::1%eth0", "2001:db8::4"], ["10.0.2.15", "192.168.1.1", "bad"]]],
    ]:
        reference, actual = [agent_addresses(program, interfaces) for program in PROGRAMS]
        if actual != reference:
            raise ValueError(f"Agent interface addresses differ: {actual} vs {reference}")
    for addresses in [
        [], ["127.1.2.3", "0.0.0.0", "169.254.9.2", "::", "::1", "fe80::a%en1", "febf::3", "bad"],
        ["2001:DB8:0:0::9%eth0", "10.1.1.1", "10.1.1.1", "192.168.2.1", "10.1.1.1", "2001:db8::9"],
        ["::ffff:192.0.2.1", "10.01.1.1", "fec0::1", "1.2.3.4%tap", "ff02::1", "fd00:0::5"],
    ]:
        compare("guest-addresses", json.dumps({"type": "addresses", "ips": addresses}).encode())
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        grant = root / "Work"
        grant.mkdir()
        (grant / "file").touch()
        (root / "outside").mkdir()
        (grant / "redirect").symlink_to(root / "outside")
        (grant / "dangling").symlink_to(root / "missing")
        (grant / "loop").symlink_to(grant / "loop")
        (root / "alias").symlink_to(grant)
        files = [str(grant), str(root / "Workshop"), str(root / "work"), str(root / "alias" / "new"),
                 "relative", *[f"{grant}/{name}" for name in (
                     "file", "file/new", "folder/new", "redirect/new", "dangling", "dangling/new",
                     "loop", "../outside", "/folder//new", ".", "file/", "file/.", "漢字")]]
        # Rust can retain non-UTF-8 target bytes. Blood must refuse a target it
        # cannot represent, even when the symlink itself has a Unicode name.
        if sys.platform.startswith("linux"):
            raw = os.fsencode(grant) + b"/bad-\xff"
            os.mkdir(raw)
            os.symlink(raw, os.fsencode(grant / "opaque"))
            payload = f"{grant}\n{grant}/opaque".encode()
            reply = run(PROGRAMS[1], "agent-policy", payload, tmp)[0][0]
            if not reply.endswith(b"Do not allowDo not allow"):
                raise ValueError("Undecodable grant target was accepted")
        compare("agent-policy", "\n".join(files).encode(), cwd=tmp)


def compare_seamless():
    def frame(value):
        header = json.dumps(value).encode()
        return b"\xf1FTV" + struct.pack("<II", len(header), 0) + header

    def read(stream):
        magic, size, payload = struct.unpack("<4sII", stream.read(12))
        if magic != b"\xf1FTV" or size > 1048576 or payload:
            raise ValueError("Invalid Seamless frame")
        return stream.read(size)

    def session(program):
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp, socket.socket(socket.AF_UNIX) as server:
            server.bind(str(Path(tmp) / "guest.sock"))
            server.listen(1)
            server.settimeout(10)
            with subprocess.Popen([program, "seamless-session"], cwd=tmp, stdin=subprocess.DEVNULL,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
                try:
                    conn, _ = server.accept()
                    with conn, conn.makefile("rb") as stream:
                        conn.settimeout(10)
                        hello = read(stream)
                        if json.loads(read(stream))["type"] != "set_time":
                            raise ValueError("Expected Tools clock synchronization")
                        conn.sendall(frame(dict(type="hello", protocol=1, version="guest", os="Windows",
                                                hostname="test", unity=True, gpu_driver=False)))
                        enable = read(stream)
                        apps = read(stream)
                        screen = dict(x=0, y=0, w=1280, h=720)
                        window = dict(id=2**63 + 7, title="Bücher", rect=dict(x=-20, y=10, w=600, h=520),
                                      popup=False, minimized=True, maximized=False, resizable=True, owner=0, icon=3)
                        report = frame(dict(type="windows", screen=screen, work_area=screen,
                                            active=window["id"], windows=[window]))
                        app = dict(name="编辑", folder="Tools", path='C:\\Tools\\Menu "1".lnk')
                        conn.sendall(report[:-1])
                        conn.sendall(report[-1:] + frame(dict(type="apps", apps=[app])))
                        actions = [read(stream) for _ in range(5)]
                        if stream.read(1):
                            raise ValueError("Unexpected extra Seamless message")
                    out, err = proc.communicate(timeout=10)
                    if proc.returncode or err or out != f"{window['id']} Bücher -20 编辑 Tools\n".encode():
                        raise ValueError(f"Unexpected guest window or application state from {program.name}")
                    return [hello, enable, apps, *actions]
                finally:
                    if proc.poll() is None:
                        proc.kill()
                        proc.wait()

    rust, blood = [session(p) for p in PROGRAMS]
    if rust != blood:
        raise ValueError(f"Different Seamless protocol messages: {rust!r} vs {blood!r}")


def tools_session(program, payload):
    def frame(header, body=b""):
        return b"\xf1FTV" + len(header).to_bytes(4, "little") + len(body).to_bytes(4, "little") + header + body

    def read(stream):
        prefix = stream.read(12)
        if len(prefix) != 12 or prefix[:4] != b"\xf1FTV":
            raise ValueError("Tools header missing")
        header, size = int.from_bytes(prefix[4:8], "little"), int.from_bytes(prefix[8:], "little")
        if header > 1048576 or size > 67108864:
            raise ValueError("Tools exceeded a frame limit")
        return stream.read(header), stream.read(size)

    with tempfile.TemporaryDirectory(dir="/tmp") as tmp, socket.socket(socket.AF_UNIX) as server:
        server.bind(str(Path(tmp) / "guest.sock"))
        server.listen(1)
        server.settimeout(10)
        path = Path(tmp) / "image"
        path.write_bytes(payload)
        before = time.time_ns()
        with path.open("rb") as source, subprocess.Popen([program, "tools-session"], cwd=tmp, stdin=source,
                                                         stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            try:
                conn, _ = server.accept()
                with conn, conn.makefile("rb") as stream:
                    conn.settimeout(10)
                    hello = read(stream)
                    clock, body = read(stream)
                    stamp = json.loads(clock)
                    if (body or stamp["type"] != "set_time" or not 0 <= stamp["nanos"] < 10**9 or
                            not before <= stamp["secs"] * 10**9 + stamp["nanos"] <= time.time_ns()):
                        raise ValueError("Unexpected Tools clock synchronization")
                    conn.sendall(b"noise\xf1" + frame(b"invalid") + frame(b'{"type":"hello"}'))
                    greeting = frame(b'{"type":"hello","protocol":1,"version":"guest","os":"Linux",'
                                     b'"hostname":"test","unity":false}', b"ignored")
                    conn.sendall(greeting[:-1])
                    conn.settimeout(0.05)
                    try:
                        conn.recv(1)
                    except socket.timeout:
                        pass
                    else:
                        raise ValueError("Tools acted before receiving a complete greeting")
                    conn.settimeout(10)
                    incoming = "Guest 🩸\n第二行".encode() + b"\xff!"
                    clipboard = frame(b'{"type":"clipboard","kind":"text"}', incoming)
                    conn.sendall(greeting[-1:] + clipboard[:-1])
                    conn.sendall(clipboard[-1:])
                    if program == PROGRAMS[1]:
                        # Force full-duplex pressure while the outgoing image is still queued.
                        conn.sendall(frame(b'{"type":"addresses","ips":[]}', payload))
                    resolution = read(stream)
                    text = read(stream)
                    if json.loads(text[0]) != {"type": "clipboard", "kind": "text"} or text[1] != "Étage 🩸\n第二行".encode():
                        raise ValueError("Unexpected Tools text clipboard frame")
                    image = read(stream)
                    power = read(stream)
                    if image[1] != payload or stream.read(1):
                        raise ValueError("Unexpected Tools image or trailing bytes")
                expected = incoming.decode(errors="replace").encode()
                if proc.communicate(timeout=10) != (expected, b"") or proc.returncode:
                    raise ValueError("Unexpected guest clipboard text or Tools client diagnostics")
                return hello, resolution, text, image, power
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()


def compare_tools_session():
    # A binary payload larger than the socket buffer exercises partial writes.
    payload = bytes(range(256)) * 8192
    rust, blood = [tools_session(p, payload) for p in PROGRAMS]
    if rust != blood:
        raise ValueError("Different Tools greeting, resolution, clipboard or restart frames")


def file_session(program, scenario):
    data = bytes(range(256)) * 2049
    desktop = r"C:\Users\Tester\Desktop"
    remote = desktop + r"\source (2).bin"
    action = {"create-error": "send", "conflict": "send", "full": "send", "short": "download", "exists": "download"}.get(scenario, scenario)
    transcript = []
    seen = set()

    def entry(name, folder=False):
        return dict(name=name, folder=folder, size=len(data), modified=1700000000,
                    created=0, read_only=False, hidden=False)

    def send(header, body=b""):
        transcript.append(("<", header))
        raw = json.dumps(header).encode()
        conn.sendall(b"\xf1FTV" + len(raw).to_bytes(4, "little") + len(body).to_bytes(4, "little") + raw + body)

    def receive():
        prefix = stream.read(12)
        if prefix[:4] != b"\xf1FTV" or len(prefix) != 12:
            raise ValueError(f"Missing Tools frame during {scenario} after {transcript[-1:]}")
        header = json.loads(stream.read(int.from_bytes(prefix[4:8], "little")))
        transcript.append((">", header))
        return header, stream.read(int.from_bytes(prefix[8:], "little"))

    def ask(what, answer, body=b"", payload=b""):
        header, binary = receive()
        request = header["request"]
        if request in seen or binary != body or header != dict(type="ask", request=request, system=False, what=what):
            raise ValueError(f"Unexpected file request {header}, expected {what}")
        seen.add(request)
        send(dict(type="answer", request=request ^ 1, result={"Err": "stale"}))
        send(dict(type="answer", request=request, result=answer), payload)

    def file(op, path, reply="done", error=None, body=b"", payload=b"", item=None, **fields):
        result = {"Err": error} if error else {"Ok": dict(reply=reply)}
        if item:
            result["Ok"]["entry"] = item
        ask(dict(ask="file", call=dict(op=op, path=path, **fields)),
            {"Ok": dict(answer="file", result=result)}, body, payload)

    with tempfile.TemporaryDirectory(dir="/tmp") as tmp, socket.socket(socket.AF_UNIX) as server:
        root = Path(tmp)
        target = root / "saved"
        source = root / "source.bin"
        source.write_bytes(data)
        (root / "empty").touch()
        os.utime(root / "empty", (1700000000, 1700000000))
        os.utime(source, (1700000000, 1700000000))
        if scenario == "exists":
            target.write_bytes(b"keep")
        server.bind(str(root / "guest.sock"))
        server.listen(1)
        server.settimeout(10)
        with subprocess.Popen([program, "tools-files"], cwd=tmp, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            try:
                proc.stdin.write(action.encode())
                proc.stdin.close()
                proc.stdin = None
                conn, _ = server.accept()
                with conn, conn.makefile("rb") as stream:
                    conn.settimeout(10)
                    receive()
                    receive()
                    send(dict(type="hello", protocol=1, version="guest", os="Linux", hostname="test", unity=False, gpu_driver=False))
                    expected = b""
                    if action == "folder":
                        # Explicit folders use the requested names and refresh the view.
                        file("look", "/data/source.bin", "entry", item=entry("source.bin"))
                        file("create", "/data/source.bin")
                        for offset in range(0, len(data), 262144):
                            file("write", "/data/source.bin", offset=offset, body=data[offset:offset + 262144])
                        file("set_times", "/data/source.bin", created=None, modified=1700000000, error="denied")
                        file("look", "/data/empty", error="not_found")
                        file("create", "/data/empty", error="not_found")
                        file("make_folder", "/data")
                        file("create", "/data/empty")
                        file("set_times", "/data/empty", created=None, modified=1700000000)
                        file("list", "/data", "entries", payload=json.dumps([entry("empty")]).encode())
                        expected = b"empty"
                    elif action == "download":
                        file("look", "/data/source", "entry", item=entry("source"))
                        if scenario == "exists":
                            expected = b"Choose a new local file."
                        else:
                            content = data if scenario == "download" else data[:-1]
                            for offset in range(0, len(content), 262144):
                                file("read", "/data/source", "data", offset=offset, length=262144,
                                     payload=content[offset:offset + 262144])
                            file("read", "/data/source", "data", offset=len(content), length=262144)
                            if scenario == "short":
                                expected = b"The guest file changed during transfer."
                    else:
                        if scenario == "legacy":
                            ask({"ask": "desktop"}, {"Err": "unsupported"})
                            file("look", "~/Desktop", "entry", item=entry(desktop, True))
                        else:
                            ask({"ask": "desktop"}, {"Ok": dict(answer="folder", path=desktop)})
                        listing = [entry("SOURCE.bin"), entry("../escape"), entry("NUL.txt"), entry("Work", True)]
                        file("list", desktop, "entries", payload=json.dumps(listing).encode())
                        expected = b"SOURCE.binWork"
                        if action == "send":
                            file("look", remote, error="not_found")
                            if scenario == "conflict":
                                file("create", remote, error="exists")
                                expected = f"'{remote}' already exists in the guest.".encode()
                            elif scenario == "create-error":
                                file("create", remote, error="full")
                                file("remove", remote)
                                expected = b"There is not enough space in the guest."
                            elif scenario == "full":
                                file("create", remote)
                                file("write", remote, offset=0, body=data[:262144], error="full")
                                file("remove", remote)
                                expected = b"There is not enough space in the guest."
                            else:
                                file("create", remote)
                                for offset in range(0, len(data), 262144):
                                    file("write", remote, offset=offset, body=data[offset:offset + 262144])
                                file("set_times", remote, created=None, modified=1700000000)
                    out, err = proc.communicate(timeout=10)
                    if out != expected or err or proc.returncode or stream.read(1):
                        raise ValueError(f"Unexpected {scenario} result {out!r} {err!r}")
                if scenario == "download":
                    if target.read_bytes() != data or int(target.stat().st_mtime) != 1700000000:
                        raise ValueError("Downloaded file contents or timestamp differ")
                elif scenario == "exists":
                    if target.read_bytes() != b"keep":
                        raise ValueError("Replaced existing host file")
                elif target.exists():
                    raise ValueError("Unexpected host file")
                if list(root.glob("*.part")):
                    raise ValueError("Leaked a temporary file")
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()
    return transcript


def compare_files():
    for name in ["", ".", "a.", ".hidden", "a b", "a ", "../test", "NUL.txt", "com¹.log", "CONOUT$",
                 "lpt0", "com10", "PRN .txt", "a\x7f", "ü.bin", "😀" * 127 + "x", "😀" * 128]:
        for parent in ["/", "C:\\data", "mixed\\/dir", "end\\"]:
            compare("file-names", "\0".join([parent, name, name.upper(), name, "a (2) b"]).encode())
    frames = []
    for scenario in ["legacy", "send", "folder", "full", "create-error", "conflict", "download", "exists", "short"]:
        frames.extend(file_session(PROGRAMS[1], scenario))
    wire = "".join(direction + json.dumps(header) + "\n" for direction, header in frames)
    (out, err), _ = run(PROGRAMS[0], "file-wire", wire.encode(), None)
    if err or list(map(json.loads, out.splitlines())) != [header for _, header in frames]:
        raise ValueError("File messages did not round trip through Rust Tools")


def agent_file_session(program, scenario, desktop_script=None):
    """Model AgentFiles in crates/core/src/remote.rs without running guest scripts."""
    action = "download" if scenario in {"denied", "invalid-seek", "invalid-count", "timeout"} else scenario
    if scenario == "short-write":
        action = "folder"
    chunk = 262144
    data = bytes(range(256)) * 2048 + b"\x00\xffend"
    desktop = "/home/O'Brien/My Desktop"
    listing = ("regular file|1|1700000000|./z ü.txt\n"
               "regular file|1|1700000000|./../escape\n"
               "directory|4096|1700000000|./Work\n"
               "regular file|1|1700000000|./NUL.txt\n"
               "bad stat\nregular file|1|1700000000|./A's file\n")
    expected = b""
    pid = 70

    def encoded(payload):
        return base64.b64encode(payload).decode()

    def request(command):
        line = stream.readline(2 * chunk)
        if not line:
            raise ValueError(f"Agent {scenario} disconnected before {command}")
        message = json.loads(line)
        if message.get("execute") != command:
            raise ValueError(f"Agent {scenario} expected {command}, got {message.get('execute')}")
        return message

    def reply(message, result, error=None):
        response = {"error": {"class": "GenericError", "desc": error}} if error else {"return": result}
        if "id" in message:
            response["id"] = message["id"]
        conn.sendall(json.dumps(response).encode() + b"\n")

    def exchange(command, arguments, result, error=None):
        message = request(command)
        if message.get("arguments") != arguments:
            raise ValueError(f"Agent {scenario} incorrect {command} arguments")
        reply(message, result, error)

    def shell(required, output="", problem=""):
        nonlocal pid
        message = request("guest-exec")
        args = message["arguments"]
        flag, script = args["arg"]
        if (args["path"] != "/bin/sh" or flag != "-c" or args.get("capture-output") is not True
                or not all(part in script for part in required)):
            raise ValueError(f"Agent {scenario} expected shell fragments {required}, got {script!r}")
        if desktop_script is not None and pid == 70 and not script.endswith(desktop_script):
            raise ValueError("Guest desktop selection differs from Rust")
        pid += 1
        reply(message, {"pid": pid})
        if pid == 71:
            exchange("guest-exec-status", {"pid": pid}, {"exited": False})
        status = {"exited": True, "exitcode": int(bool(problem))}
        if output:
            status["out-data"] = encoded(output.encode())
        if problem:
            status["err-data"] = encoded(problem.encode())
        exchange("guest-exec-status", {"pid": pid}, status)

    def transfer(path, upload):
        offsets = list(range(0, len(data), chunk))
        if not upload:
            offsets.append(len(data))
        for handle, offset in enumerate(offsets, 40):
            part = data[offset:offset + chunk]
            exchange("guest-file-open", {"path": path, "mode": "r+" if upload else "r"}, handle)
            if scenario == "invalid-seek":
                exchange("guest-file-seek", {"handle": handle, "offset": offset, "whence": 0}, {})
                exchange("guest-file-close", {"handle": handle}, {})
                return
            exchange("guest-file-seek", {"handle": handle, "offset": offset, "whence": 0},
                     {"position": offset, "eof": not part})
            denied = scenario == "denied" and offset == chunk
            if scenario == "timeout":
                request("guest-file-read")
                if request("guest-file-close")["arguments"] != {"handle": handle}:
                    raise ValueError("Agent failed to release the open handle on timeout")
                return
            if scenario == "invalid-count":
                exchange("guest-file-read", {"handle": handle, "count": chunk}, {"count": "invalid"})
                exchange("guest-file-close", {"handle": handle}, {})
                return
            if scenario == "short-write":
                exchange("guest-file-write", {"handle": handle, "buf-b64": encoded(part)},
                         {"count": len(part) - 1, "eof": False})
                exchange("guest-file-close", {"handle": handle}, {})
                return
            if upload:
                exchange("guest-file-write", {"handle": handle, "buf-b64": encoded(part)},
                         {"count": len(part), "eof": False})
            else:
                exchange("guest-file-read", {"handle": handle, "count": chunk},
                         {"count": len(part), "buf-b64": encoded(part), "eof": not part},
                         "Permission denied" if denied else None)
            exchange("guest-file-close", {"handle": handle}, {})
            if denied:
                return

    with tempfile.TemporaryDirectory(dir="/tmp") as tmp, socket.socket(socket.AF_UNIX) as server:
        root = Path(tmp)
        target = root / "saved"
        source = root / "source.bin"
        source.write_bytes(data)
        os.utime(source, (1700000000, 1700000000))
        server.bind(str(root / "guest.sock"))
        server.listen(1)
        server.settimeout(10)
        with subprocess.Popen([program, "agent-files"], cwd=tmp, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            try:
                proc.stdin.write(action.encode())
                proc.stdin.close()
                proc.stdin = None
                conn, _ = server.accept()
                with conn, conn.makefile("rb") as stream:
                    conn.settimeout(10)
                    agent_sync(conn, stream)
                    conn.sendall(b'{"return":{}}\n')
                    if action == "browse":
                        shell(["XDG_DESKTOP_DIR"], desktop + "\n")
                        shell([r"'/home/O'\''Brien/My Desktop'", "find", "%F|%s|%Y|%n"], listing)
                        expected = "WorkA's filez ü.txt".encode()
                    elif action == "folder":
                        folder = ["'/data'", "find", "%F|%s|%Y|%n"]
                        shell(["stat -L", "'/data/source.bin'"], problem="No such file or directory")
                        shell([": > '/data/source.bin'"])
                        transfer("/data/source.bin", True)
                        if scenario == "short-write":
                            shell(["rm -f '/data/source.bin'"])
                            expected = b"The guest could not do this with '/data/source.bin'."
                        else:
                            shell(["touch -d @1700000000 '/data/source.bin'", "chown", "stat -c %u:%g '/data'", "'/data/source.bin'"])
                            shell(folder, listing + f"regular file|{len(data)}|1700000000|./source.bin\n")
                            expected = "WorkA's filesource.binz ü.txt".encode()
                    else:
                        shell(["stat -L", "'/data/source'"], f"regular file|{len(data)}|1700000000|/data/source\n")
                        transfer("/data/source", False)
                        if scenario == "timeout":
                            expected = b"The QEMU guest agent is not responding."
                        if scenario in {"invalid-seek", "invalid-count"}:
                            expected = b"The guest could not do this with '/data/source'."
                        if scenario == "denied":
                            expected = b"The guest denies access to '/data/source'. Try again with system rights."
                    out, err = proc.communicate(timeout=10)
                    if out != expected or err or proc.returncode or stream.read(1):
                        raise ValueError(f"Unexpected agent {scenario} result {out!r} {err!r}")
                if scenario == "download":
                    if target.read_bytes() != data or int(target.stat().st_mtime) != 1700000000:
                        raise ValueError("Agent download contents or timestamp differ")
                elif target.exists():
                    raise ValueError(f"Unexpected agent {scenario} output file")
                if list(root.glob("*.part")):
                    raise ValueError("Agent leaked a temporary file")
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()


def compare_guest_power():
    compare("file-routes", b"")
    (desktop, err), _ = run(PROGRAMS[0], "desktop-script", b"", None)
    if err or not desktop:
        raise ValueError("Missing Rust desktop selection script")
    agent_file_session(PROGRAMS[1], "browse", desktop.decode())
    for scenario in ["folder", "download", "denied", "short-write", "invalid-seek", "invalid-count", "timeout"]:
        agent_file_session(PROGRAMS[1], scenario)
    compare_files()
    compare_tools_session()
    compare_agent_policy()
    compare_seamless()
    for channel in ["agent", "tools"]:
        for mode in ["reboot", "powerdown"]:
            rust, blood = [power_exchange(p, channel, mode) for p in PROGRAMS]
            if rust != blood:
                raise ValueError(f"Different {channel} messages for {mode}")
    for case in ["error", "invalid", "timeout"]:
        for program in PROGRAMS:
            power_exchange(program, "agent", "reboot", case)


def check_host_audio():
    mac = platform.system() == "Darwin"
    mode = "mac-audio" if mac else "linux-audio"
    preferred, second = ("coreaudio", "sdl") if mac else ("pa", "pipewire")
    for listing, expected in [(f"none\n{second}\n {preferred} \r\n", preferred),
                              (f"AVAILABLE AUDIO DRIVERS:\n{second}\n", second),
                              ("unexpected output", preferred)]:
        for program in PROGRAMS:
            with tempfile.TemporaryDirectory() as folder:
                for arch, drivers in [("aarch64", listing), ("x86_64", "none\nwav\n")]:
                    shim = Path(folder) / f"qemu-system-{arch}"
                    shim.write_text('#!/bin/sh\n[ "$*" = "-audiodev help" ] || exit 2\n'
                                    f'echo {arch} >> calls\nprintf "%s" \'{drivers}\'\n')
                    shim.chmod(0o700)
                result = subprocess.run([program, mode], cwd=folder, env={**os.environ, "PATH": folder},
                                        timeout=15, capture_output=True, check=True)
                calls = (Path(folder) / "calls").read_text().splitlines()
                if (result.stderr or result.stdout != f"{expected}\nnone\n".encode() * 2
                        or calls != ["aarch64", "x86_64"]):
                    raise ValueError(f"{program.name} host audio selection or caching failed")


def compare_plan(raw, directory, mode="plan"):
    """Compare ordered arguments, allowing only the two monitor transports and initial pause."""
    config = json.loads(raw)
    plans = []
    for program in PROGRAMS:
        (data, stderr), _ = run(program, mode, raw, directory)
        if stderr or not data.endswith(b"\0"):
            raise ValueError(f"{program.name} invalid plan output")
        plans.append(data[:-1].decode().split("\0"))
    rust, blood = plans
    prefix = uuid.UUID(config["id"]).hex[:12]
    if rust[-2:] != ["-qmp", f"unix:/run/{prefix}.qmp,server=on,wait=off"]:
        raise ValueError("Unexpected Rust monitor")
    if blood[2:5] != ["-S", "-qmp", "stdio"]:
        raise ValueError("Unexpected Blood startup or monitor")
    expected, actual = rust[:-2], blood[:2] + blood[5:]
    if actual != expected:
        pos = next((i for i, pair in enumerate(zip(expected, actual)) if pair[0] != pair[1]),
                   min(len(expected), len(actual)))
        raise ValueError(f"{config['guest']} plan argument {pos}: {expected[pos:pos+2]} != {actual[pos:pos+2]}")


def lan_connect(path):
    deadline = time.monotonic() + 5
    while True:
        peer = socket.socket(socket.AF_UNIX)
        peer.settimeout(4)
        try:
            peer.connect(str(path))
            return peer
        except (FileNotFoundError, ConnectionRefusedError):
            peer.close()
            if time.monotonic() >= deadline:
                raise
            time.sleep(0.02)


def lan_frame(to, source, data=b"test"):
    packet = bytes([to]) * 6 + bytes([source]) * 6 + data
    return len(packet).to_bytes(4, "big") + packet


def lan_expect(peer, frame):
    data = bytearray()
    while len(data) < len(frame):
        part = peer.recv(len(frame) - len(data))
        if not part:
            raise ValueError("LAN peer disconnected early")
        data.extend(part)
    if data != frame:
        raise ValueError("LAN switch delivered an unexpected frame")


def check_lan_switch(program, folder, blood):
    key = uuid.uuid4().hex[:8]
    path = (Path(f"/tmp/ep-blood-{os.geteuid()}") if blood else folder) / f"lan-{key}"
    if path.exists() or path.with_name(f".{path.name}.lock").exists():
        raise ValueError("Test segment already exists")
    with subprocess.Popen([program, "--lan-switch", key], cwd=folder, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE) as proc:
        try:
            with lan_connect(path) as a, lan_connect(path) as b, lan_connect(path) as c:
                # Connecting does not guarantee the switch has accepted every peer.
                time.sleep(0.2)
                broadcast = lan_frame(255, 2)
                a.sendall(broadcast[:2])
                a.sendall(broadcast[2:9])
                a.sendall(broadcast[9:])
                for peer in (b, c):
                    lan_expect(peer, broadcast)
                reply = lan_frame(2, 4)
                b.sendall(reply * 3)
                lan_expect(a, reply * 3)
                b.sendall(lan_frame(4, 4))
                if select.select([a, b, c], [], [], 0.15)[0]:
                    raise ValueError("Learned unicast leaked to another LAN port")
                # A MAC can move between ports. An oversized packet disconnects its sender.
                moved = lan_frame(4, 2, bytes(68 * 1024 - 12))
                c.sendall(moved[:3])
                c.sendall(moved[3:127])
                c.sendall(moved[127:])
                lan_expect(b, moved)
                b.sendall(reply)
                lan_expect(c, reply)
                c.sendall((68 * 1024 + 1).to_bytes(4, "big"))
                if c.recv(1):
                    raise ValueError("Switch accepted oversized frame")
                with lan_connect(path) as d:
                    time.sleep(0.15)
                    b.sendall(reply)
                    for peer in (a, d):
                        lan_expect(peer, reply)
        finally:
            proc.terminate()
            out, err = proc.communicate(timeout=5)
            if out or err:
                raise ValueError(f"LAN switch emitted diagnostics {out!r} {err!r}")
            if path.is_socket():
                path.unlink()
            if blood:
                path.with_name(f".{path.name}.lock").unlink(missing_ok=True)


def compare_networks():
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp).resolve()
        run(PROGRAMS[0], "create", b"", folder)
        config = next(c for c in (json.loads(p.read_bytes()) for p in folder.glob("*.ftvm"))
                      if c["guest"] == "windows-xp")
        rules = [dict(udp=False, host_port=2222, guest_port=22),
                 dict(udp=True, host_ip="0.0.0.0", host_port=5353, guest_port=53)]
        networks = [dict(kind="nat"), dict(kind="host-only"), dict(kind="bridged", name="Tap, Test"),
                    dict(kind="lan-segment", name="Lab Étage"), dict(kind="lan-segment", name="lab étage")]
        config["nics"] = [dict(id=f"net{i}", mac=f"52:54:00:11:22:{i:02x}", model=model, network=net,
                               connect_at_power_on=i != 2, forwards=rules)
                          for i, (net, model) in enumerate(zip(networks, ["ne2k-pci", "e1000", "ne2k-isa",
                                                                          "rtl8139", "pcnet"], strict=True))]
        compare_plan(json.dumps(config).encode(), folder)
        compare_plan(json.dumps(config).encode(), folder, "subnet-plan")
        config["nics"][2]["network"]["name"] = "en0"
        compare_plan(json.dumps(config).encode(), folder)
        for address, first in [
            ("10.0.0.0", "4"), ("172.16.3.0", "239"), (" 192.168.3.0 ", " +004 "),
            ("172.15.3.0", "10"), ("172.32.0.0", "10"), ("192.168.1.1", "128"),
            ("10.01.0.0", "20"), ("invalid", "3"), ("10.0.0.0", "240"),
            ("10.0.0.0", "3"), ("10.0.0.0", "1_0"), ("10.0.0.0", ""),
        ]:
            payload = f"{address}\0{first}".encode()
            rust, blood = [run(p, "subnet", payload, folder)[0] for p in PROGRAMS]
            if rust != blood or rust[1] or not rust[0]:
                raise ValueError(f"Subnet mismatch for {payload!r} {rust!r} {blood!r}")
        for i, program in enumerate(PROGRAMS):
            check_lan_switch(program, folder, bool(i))
        name = f"Lab {uuid.uuid4().hex}"
        key = hashlib.sha256(name.lower().encode()).hexdigest()[:8]
        path = Path(f"/tmp/ep-blood-{os.geteuid()}/lan-{key}")
        config.update(memory_mib=256, sound=False)
        config["nics"] = [dict(config["nics"][3], network=dict(kind="lan-segment", name=name), forwards=[]),
                          dict(config["nics"][0], network=dict(kind="nat"), forwards=[
                              dict(udp=udp, host_ip="127.0.0.1", host_port=0, guest_port=5555) for udp in (False, True)])]
        saved = folder / "saved.ftvm"
        saved.write_text(json.dumps(config))
        compare_plan(saved.read_bytes(), folder)
        output, _ = run(PROGRAMS[1], "saved", uuid.UUID(config["id"]).hex.encode(), folder)
        if output != (b"prelaunch\nrunning\npaused\nrunning\n", b"") or not path.is_socket():
            raise ValueError(f"LAN and forwarding startup failed {output!r}")
        inode = path.stat().st_ino
        with lan_connect(path) as first, lan_connect(path) as second:
            duplicate = subprocess.run([PROGRAMS[1], "--start-lan", key], capture_output=True,
                                       timeout=5, check=True)
            if duplicate.stdout or duplicate.stderr or inode != path.stat().st_ino:
                raise ValueError("Duplicate startup disturbed the existing LAN switch")
            time.sleep(0.1)
            frame = lan_frame(255, 2)
            first.sendall(frame)
            lan_expect(second, frame)


def compare_creation(ids, sizes=None):
    outputs = []
    for program in PROGRAMS:
        with tempfile.TemporaryDirectory() as directory:
            logs, _ = run(program, "create-disks" if sizes else "create", b"", directory)
            if logs != (b"", b""):
                raise ValueError(f"{program.name} emitted diagnostics during creation: {logs}")
            configs = {}
            identifiers = set()
            expected_files = set()
            for path in Path(directory).glob("*.ftvm"):
                expected_files.add(path.name)
                raw = path.read_bytes()
                doc = json.loads(raw)
                identifier = uuid.UUID(doc.pop("id"))
                mac = doc["nics"][0].pop("mac")
                if identifier.version != 4 or identifier in identifiers or not re.fullmatch("52:54:00(:[0-9a-f]{2}){3}", mac):
                    raise ValueError(f"{program.name} invalid UUID or MAC for {path.name}")
                identifiers.add(identifier)
                if path.name != doc["name"] + ".ftvm":
                    raise ValueError(f"Incorrect VM filename {path.name}")
                if sizes:
                    image = doc["disks"][0]["file"]
                    volume = doc["setup_volume"]
                    expected_files.update([image, volume])
                    info = json.loads(subprocess.check_output(
                        ["qemu-img", "info", "--output=json", image], cwd=directory, timeout=30))
                    if (info["format"] != "qcow2" or info["virtual-size"] != sizes[doc["guest"]]
                            or "backing-filename" in info):
                        raise ValueError(f"Unexpected disk info {info}")
                    subprocess.run(["qemu-img", "check", "-q", image], cwd=directory, check=True, timeout=30)
                    expected = bytes([0, 255, ids.index(doc["guest"]), 13, 10])
                    if (Path(directory) / volume).read_bytes() != expected:
                        raise ValueError(f"Bad setup media for {path.name}")
                configs[path.name] = doc
                if program == PROGRAMS[1]:
                    compare_plan(raw, directory)
                    if not sizes:
                        compare_plan(raw, directory, "whpx-plan")
                        compare_plan(raw, directory, {"Darwin": "hvf-plan", "Linux": "kvm-plan"}[platform.system()])
                    status, _ = run(PROGRAMS[0], "problems", raw, directory)
                    if status != (b"", b""):
                        raise ValueError(f"Rust failed to load Blood VM {path.name}: {status}")
            if set(os.listdir(directory)) != expected_files:
                raise ValueError(f"{program.name} unexpected VM files")
            if sorted(c["guest"] for c in configs.values()) != sorted(ids):
                raise ValueError(f"{program.name} did not create every guest profile")
            outputs.append(configs)
    reference, blood = outputs
    for path, config in reference.items():
        if blood.get(path) != config:
            fields = [key for key in config.keys() | blood[path].keys() if config.get(key) != blood[path].get(key)]
            raise ValueError(f"Creation mismatch for {path} in {fields}")


def compare_storage():
    """Compare real wizard disk operations, including bytes independent of the VM metadata."""
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        raw = root / "source ü.raw"
        payload = bytes(range(256)) * 16384
        raw.write_bytes(payload)
        qcow = root / "source.qcow2"
        overlay = root / "changes.qcow2"

        def image(*args):
            return subprocess.check_output(["qemu-img", *args], timeout=60)

        image("convert", "-f", "raw", "-O", "qcow2", raw, qcow)
        image("create", "-q", "-f", "qcow2", "-F", "qcow2", "-b", qcow, overlay)
        originals = {p: p.read_bytes() for p in [raw, qcow, overlay]}
        probe = root / "allocation-probe.qcow2"
        result = subprocess.run(["qemu-img", "create", "-q", "-f", "qcow2", "-o", "preallocation=falloc",
                                 probe, "4M"], capture_output=True, timeout=30)
        unsupported = b"Unsupported preallocation mode: falloc" in result.stderr
        if not unsupported:
            result.check_returncode()
        for mode, source, expected in [
            ("attach", raw, ""), ("attach", qcow, ""), ("attach", "local", ""),
            ("attach", "local-dot", ""), ("attach", "local-absolute-dot", ""),
            ("attach", root / "missing.img", "missing"), ("attach", root, "missing"),
            ("import", raw, ""), ("import", qcow, ""), ("import-grow", qcow, ""),
            ("import", overlay, "dependent"), ("preallocate", None, "unsupported-preallocation" if unsupported else ""),
            ("import", raw, "occupied"),
        ]:
            documents = []
            for program in PROGRAMS:
                with tempfile.TemporaryDirectory(dir=root) as work:
                    folder = Path(work)
                    target = folder / "Storage test.qcow2"
                    config = folder / "Storage test.ftvm"
                    path = source
                    local = isinstance(source, str) and source.startswith("local")
                    if local:
                        path = folder / "local drive.img"
                        path.write_bytes(payload)
                    if expected == "occupied":
                        target.write_bytes(b"keep")
                    before = {p: p.read_bytes() for p in folder.iterdir()}
                    data = os.fsencode(path) if path else b""
                    if source == "local-dot":
                        data = b"././local drive.img"
                    elif source == "local-absolute-dot":
                        data = os.fsencode(folder) + b"//./local drive.img"
                    logs, _ = run(program, mode, data, folder)
                    if logs != ((expected + "\n").encode() if expected else b"", b""):
                        raise ValueError(f"{program.name} {mode} {source} unexpected response {logs}")
                    if expected:
                        if before != {p: p.read_bytes() for p in folder.iterdir()}:
                            raise ValueError(f"{program.name} {mode} left files after {expected}")
                        continue
                    document = json.loads(config.read_bytes())
                    if uuid.UUID(document.pop("id")).version != 4:
                        raise ValueError("Invalid VM identifier")
                    document["nics"][0].pop("mac")
                    documents.append(document)
                    files = {config, *before}
                    if mode == "attach":
                        disk = path.name if local else str(path)
                        if document["disks"][0]["file"] != disk or path.read_bytes() != (payload if local else originals[path]):
                            raise ValueError(f"{program.name} attachment path or source changed")
                    else:
                        files.add(target)
                        image("check", "-q", target)
                        info = json.loads(image("info", "--output=json", target))
                        size = len(payload) if mode == "import" else 1 << 30
                        if info["format"] != "qcow2" or "backing-filename" in info or info["virtual-size"] != size:
                            raise ValueError(f"{program.name} {mode} incorrect image properties")
                        if source:
                            # Non-strict comparison permits an all-zero extension and checks all other bytes.
                            image("compare", "-q", "-f", "raw", "-F", "qcow2", raw, target)
                        elif info["actual-size"] < size or target.stat().st_blocks * 512 < size:
                            raise ValueError(f"{program.name} preallocation left a sparse-sized header")
                    if set(folder.iterdir()) != files:
                        raise ValueError(f"{program.name} {mode} unexpected files")
                    if any(p.read_bytes() != content for p, content in originals.items()):
                        raise ValueError(f"{program.name} {mode} modified an input disk")
            if documents and documents[0] != documents[1]:
                raise ValueError(f"Storage settings differ for {mode} {source}")
        # Short or externally stored QCOW2 inputs must fail before conversion.
        external = bytearray(originals[qcow][:104])
        external[79] |= 4
        for content in [b"QFI\xfb", external]:
            source = root / "invalid.qcow2"
            source.write_bytes(content)
            with tempfile.TemporaryDirectory(dir=root) as work:
                result = subprocess.run([PROGRAMS[1], "import"], input=os.fsencode(source),
                                        cwd=work, capture_output=True, timeout=30)
                if not result.returncode or list(Path(work).iterdir()) or source.read_bytes() != content:
                    raise ValueError("Invalid import left an output file or altered its source")
        return "preallocation-unsupported" if unsupported else "preallocation"


def check_creation_failure():
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp) / "vm"
        folder.mkdir()
        tool = Path(tmp) / "qemu-img"
        tool.write_text('#!/bin/sh\nset -eu\nif [ "$1" = "--version" ]; then echo "qemu-img version 9.2"; exit 0; fi\nprintf partial > "$7"\ntouch ../attempted\nexit 1\n')
        tool.chmod(0o700)
        result = subprocess.run([PROGRAMS[1], "create-disks"], cwd=folder, capture_output=True,
                                env={**os.environ, "PATH": tmp + os.pathsep + os.environ["PATH"]}, timeout=30)
        if not result.returncode or not (Path(tmp) / "attempted").exists() or list(folder.iterdir()):
            raise ValueError("Partial disk was not rolled back after qemu-img failed")
        for name in [b"existing.ftvm"] + ([b"raw-\xff"] if sys.platform.startswith("linux") else []):
            path = folder / os.fsdecode(name)
            path.write_bytes(b"keep")
            result = subprocess.run([PROGRAMS[1], "create"], cwd=folder, capture_output=True, timeout=30)
            if not result.returncode or list(folder.iterdir()) != [path] or path.read_bytes() != b"keep":
                raise ValueError("Creation must leave occupied scratch directories untouched")
            path.unlink()


def compare_library():
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp) / "machines"
        compare("library", b"", cwd=tmp)
        (root / "archive" / "old").mkdir(parents=True)
        (root / "directory.ftvm").mkdir()
        for name in [".ftvm", "one.ftvm", "two.FtVm", "config.ftvm.bak", "notes", "archive/.hidden.ftvm",
                     "archive/old/テスト.ftvm", "directory.ftvm/vm.ftvm"]:
            (root / name).touch()
        (root / "loop").symlink_to(root, target_is_directory=True)
        (root / "linked.ftvm").symlink_to(root / "one.ftvm")
        (root / "absent.ftvm").symlink_to(root / "missing")
        (root / "two\nlines.ftvm").touch()
        if sys.platform.startswith("linux"):
            raw = os.fsencode(root) + b"/raw-\xff"
            os.mkdir(raw)
            for name in [raw + b".FTVM", raw + b"/child.ftvm", raw + b"/\xfe.ftvm"]:
                with open(name, "xb"):
                    pass
        for depth in range(4):
            compare("library", b"+" * depth, cwd=tmp)
        target = root.rename(Path(tmp) / "selected")
        root.symlink_to(target, target_is_directory=True)
        compare("library", b"++", cwd=tmp)


def compare_configs():
    base = dict(format=1, id="d61fc3cc-f169-4910-84f1-5e758acd7488", name="Bench", guest="other-arm64",
                arch="aarch64", firmware="uefi", cpu=dict(sockets=1, cores=2), memory_mib=64)
    drives = [dict(id=f"disc{i}") for i in range(4)] + [dict(id=f"fd{i}", kind="floppy") for i in range(3)]
    disks = [dict(id="disc0", file="disk.qcow2", bus="ide")]
    rules = [dict(host_ip=host, host_port=2200, guest_port=22, udp=False)
             for host in ["", "0.0.0.0", "127.0.0.1", "0.0.0.256", "00.0.0.0", "1.2.3", "::1"]]
    nics = [dict(id=key, model="ne2k-isa", mac="ff:00:11:22:33:44", network=dict(kind="nat"), forwards=rules)
            for key in ["b?", "a!", "a!"]]
    board = dict(old_pc=True, acpi_tables=["ok.aml", "a/invalid"], firmware="nul",
                 config_files={"opt/é": "a", "z": "..", "opt/" + "a" * 52: "valid", "a": "CON"},
                 identity={"version": "1", "bad": "field"})
    with tempfile.TemporaryDirectory() as tmp:
        for updates in [{}, dict(id="invalid"), dict(arch="arm"), dict(firmware="unknown"), dict(memory_mib=-1),
                        dict(cpu=dict(sockets=2**32, cores=1)), dict(guest=None), dict(format=2), dict(firmware="bios", memory_mib=63), dict(arch="x86_64", memory_mib=3),
                        dict(name="Lpt0.img", cpu=dict(sockets=0, cores=0)), dict(options=dict(board=board)),
                        dict(serial_ports=[dict(id="", target=dict(kind="tcp", path=1234))]),
                        dict(drives=[dict(id="fd0", kind="invalid")]), dict(disks=[dict(id="disk0", bus="virtio")]),
                        dict(drives=[dict(id="cd0", media=dict(kind="image"))]),
                        dict(disks=[dict(id="disk0", file="drive", bus="bad")]),
                        dict(serial_ports=[dict(id="serial0", target=dict(kind="tcp", path=65536))]),
                        dict(nics=[dict(nics[0], model="missing")]), dict(nics=[dict(nics[0], network={})]),
                        dict(nics=nics), dict(drives=drives, disks=disks),
                        dict(arch="x86_64", firmware="uefi-secure", drives=drives, disks=disks, nics=nics),
                        dict(firmware="uefi-secure", drives=drives, disks=disks, nics=nics, options=dict(board=board))]:
            compare("problems", json.dumps({**base, **updates}).encode(), cwd=tmp)
        compare("problems", json.dumps(base).encode() + b" \n", cwd=tmp)
        for broken in [b"", b"{}", b"{", b"null", json.dumps(base).encode() + b"{}"]:
            compare("problems", broken, cwd=tmp)


def snapshot_trace(program, folder):
    (folder / ".saved.ftvm.lock").touch()
    saved = folder / "saved.ftvm"
    key = "c17a5d0858ed445db1c9c539cbc12345"
    disks = [dict(id=f"disk{i}", file=file, bus="virtio", independent=i == 2)
             for i, file in enumerate(["System disk.qcow2", "Data.qcow2", "Independent.qcow2"])]
    config = dict(format=1, id=str(uuid.UUID(key)), name="Bench", guest="alpine-x64", arch="x86_64",
                  firmware="uefi", cpu=dict(sockets=1, cores=2), memory_mib=256, disks=disks,
                  future_setting={"preserved": True})
    saved.write_text(json.dumps(config), encoding="utf-8")
    ids = {}
    created = {}
    trace = []

    def qemu(*args):
        return subprocess.check_output(args, cwd=folder, timeout=30)

    def write(pattern):
        for i, disk in enumerate(json.loads(saved.read_bytes())["disks"]):
            qemu("qemu-io", "-f", "qcow2", "-c", f"write -P {pattern + i} {pattern * 8192} 4096", disk["file"])

    def contents():
        return {p.name: hashlib.sha256(p.read_bytes()).digest() for p in folder.iterdir()}

    def checkpoint():
        images = {}
        for image in sorted(folder.glob("*.qcow2")):
            qemu("qemu-img", "check", "-q", image.name)
            info = json.loads(qemu("qemu-img", "info", "--output=json", image.name))
            qemu("qemu-img", "convert", "-O", "raw", image.name, "verify.raw")
            raw = folder / "verify.raw"
            images[image.name] = (info.get("backing-filename"), hashlib.sha256(raw.read_bytes()).hexdigest())
            raw.unlink()
        trace.append(("disk contents", images))

    def step(action, label="", name="", *, expected=key, reject=False, interrupted=False):
        before = contents() if reject or action == "list" else None
        target = ids[label] if action in ("rename", "restore", "delete") else ""
        request = "\0".join([expected, action, target, name]).encode()
        today = time.strftime("%Y-%m-%d", time.gmtime())
        (out, err), _ = run(program, "snapshot", request, folder)
        if err or (action != "list" and bool(out) != (reject or interrupted)):
            raise ValueError(f"{program.name} unexpected {action} {label} result {out!r} {err!r}")
        if before is not None and contents() != before:
            raise ValueError(f"{program.name} modified files during {action} {label}")
        # Decode both implementations' files with VmConfig::load to apply identical serde defaults.
        (data, diagnostics), _ = run(PROGRAMS[0], "snapshot-config", b"", folder)
        if diagnostics:
            raise ValueError(diagnostics)
        state = json.loads(data)
        tree = state.get("snapshots", {})
        items = tree.get("items", [])
        if (action == "take" or (action == "power-off" and label)) and not reject:
            new_id = items[-1]["id"]
            if new_id in ids.values() or uuid.UUID(new_id).version != 4:
                raise ValueError(f"{program.name} invalid new snapshot id")
            ids[label] = new_id
            created[label] = items[-1]["created"]
            if created[label][:10] not in (today, time.strftime("%Y-%m-%d", time.gmtime())):
                raise ValueError(f"{program.name} incorrect snapshot date")
        if action == "list":
            listing = "".join(f"{s['id']}|{s['name']}|{s['created'][:10]}|"
                              f"{str(s['id'] == tree['current']).lower()}\n" for s in items)
            if out != listing.encode():
                raise ValueError(f"{program.name} snapshot list disagrees with saved tree: {out!r}")
        aliases = {v: k for k, v in ids.items()}
        if tree:
            tree["current"] = aliases[tree["current"]] if tree["current"] else None
        for item in items:
            item["id"] = aliases[item["id"]]
            item["parent"] = aliases[item["parent"]] if item["parent"] else None
            if item.pop("created") != created[item["id"]]:
                raise ValueError(f"{program.name} changed a snapshot timestamp")
        trace.append((f"{action} {label}", state, sorted(p.name for p in folder.iterdir())))
        return state

    for disk in disks:
        qemu("qemu-img", "create", "-q", "-f", "qcow2", disk["file"], "1M")
    write(10)
    step("list")
    step("take", name="Wrong machine", expected="0" * 32, reject=True)
    step("take", name="  ", reject=True)
    data = folder / disks[1]["file"]
    hidden = data.rename(folder / "missing")
    step("take", name="Missing second disk", reject=True)
    hidden.rename(data)
    step("take", "root", "  Original  ")
    step("rename", "root", "  ", reject=True)
    step("rename", "root", "  Café  ")
    write(20)
    step("take", "left", "Branch A")
    write(30)
    step("list")
    hidden = data.rename(folder / "missing")
    step("restore", "root", reject=True)
    hidden.rename(data)
    state = json.loads(saved.read_bytes())
    state.update(name="Renamed VM", description="Keep this", memory_mib=512,
                 options=dict(auto_protect=dict(enabled=True, interval_minutes=120, keep=5)))
    saved.write_text(json.dumps(state), encoding="utf-8")
    step("restore", "root")
    checkpoint()
    write(40)
    step("take", "right", "Branch B")
    write(50)
    original = saved.read_bytes()
    state = json.loads(original)
    root = state["snapshots"]["items"][0]
    clone = folder / "linked.ftvm"
    clone.write_bytes(original)
    root["clones"] = [clone.name]
    saved.write_text(json.dumps(state), encoding="utf-8")
    step("delete", "root", reject=True)
    clone.unlink()
    root.update(clones=[], memory="shared.vmsn")
    state["saved_state"] = dict(file="shared.vmsn", shared=True)
    memory = folder / "shared.vmsn"
    memory.write_bytes(b"saved memory")
    saved.write_text(json.dumps(state), encoding="utf-8")
    step("delete", "root", reject=True)
    memory.unlink()
    saved.write_bytes(original)
    step("delete", "root")
    checkpoint()
    step("restore", "left")
    step("list")
    checkpoint()
    step("delete", "right")
    step("delete", "right", reject=True)
    write(60)
    # Interrupt after disk0 commits. A retry must continue from the saved disk1 entry.
    active = folder / json.loads(saved.read_bytes())["disks"][1]["file"]
    hidden = active.rename(folder / "missing")
    partial = step("delete", "left", interrupted=True)["snapshots"]["items"][0]
    if not partial["deleting"] or set(partial["disks"]) != {"disk1"}:
        raise ValueError(f"{program.name} failed to persist deletion progress")
    hidden.rename(active)
    step("restore", "left", reject=True)
    step("delete", "left")
    step("list")
    checkpoint()

    def policy(action):
        doc = json.loads(saved.read_bytes())
        doc.setdefault("options", {})["on_power_off"] = action
        saved.write_text(json.dumps(doc), encoding="utf-8")

    for action in ("nothing", "revert-to-snapshot"):
        policy(action)
        before = contents()
        step("power-off")
        if contents() != before:
            raise ValueError(f"{program.name} changed disks or configuration during {action} without snapshots")
    policy("take-snapshot")
    step("take", "collision", "Snapshot 2")
    write(70)
    state = step("power-off", "automatic")
    if state["snapshots"]["items"][-1]["name"] != "Snapshot 3":
        raise ValueError("Power-off snapshot name collided with an existing name")
    checkpoint()
    write(80)
    policy("revert-to-snapshot")
    step("power-off")
    checkpoint()
    return trace


def compare_imports():
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        raw = root / "Test café.raw"
        raw.write_bytes(bytes(range(256)) * 4096)
        disk = root / "boot.vmdk"
        subprocess.run(["qemu-img", "convert", "-f", "raw", "-O", "vmdk", raw, disk], check=True, timeout=30)
        raw.write_bytes(bytes(reversed(range(256))) * 4096)
        vmx = root / "Test.vmx"
        vmx.write_text("""displayName = "Old"
displayName = "New"
guestOS = "ubuntu-64"
numvcpus = "6"
cpuid.coresPerSocket = "2"
memsize = "2048"
scsi0:0.present = "TRUE"
scsi0:0.fileName = "boot.vmdk"
ethernet0.present = "TRUE"
ethernet0.connectionType = "hostonly"
ethernet1.present = "TRUE"
ethernet1.connectionType = "bridged"
""")
        xml = root / "Test.ovf"
        xml.write_text("""<Envelope xmlns:ovf="urn:ovf"><References>
<File ovf:id="a" ovf:href="absent.raw"/><File ovf:id="a" ovf:href="boot.vmdk"/><File ovf:id="b" ovf:href="Test café.raw"/>
</References><DiskSection><Disk ovf:diskId="disk" ovf:fileRef="b"/><Disk ovf:diskId="disk" ovf:fileRef="a"/></DiskSection>
<VirtualSystem><Name>Rock &amp; Roll</Name><OperatingSystemSection><Description>Ubuntu</Description></OperatingSystemSection>
<VirtualHardwareSection>
<Item><ResourceType>3</ResourceType><VirtualQuantity>4</VirtualQuantity></Item>
<Item><ResourceType>4</ResourceType><VirtualQuantity>2</VirtualQuantity><AllocationUnits>byte * 2^30</AllocationUnits></Item>
<Item><ResourceType>10</ResourceType></Item>
<Item><ResourceType>5</ResourceType><InstanceID>1</InstanceID></Item>
<Item><ResourceType>6</ResourceType><InstanceID>1</InstanceID></Item>
<Item><ResourceType>17</ResourceType><Parent>1</Parent><HostResource>ovf:/disk/disk</HostResource></Item>
<StorageItem><ResourceType>17</ResourceType><HostResource>ovf:/file/b</HostResource></StorageItem>
</VirtualHardwareSection></VirtualSystem></Envelope>""")
        archive = root / "Test.ova"
        with tarfile.open(archive, "w", format=tarfile.USTAR_FORMAT) as tar:
            for item in [disk, xml, raw]:
                tar.add(item, arcname=item.name)
        loose = []
        for fmt, suffix in [("qcow2", "qcow2"), ("vdi", "vdi"), ("vhdx", "vhdx"), ("vpc", "vhd"), ("qcow2", "img")]:
            image = root / f"loose.{suffix}"
            subprocess.run(["qemu-img", "convert", "-f", "raw", "-O", fmt, raw, image], check=True, timeout=30)
            loose.append(image)
        originals = {p: p.read_bytes() for p in root.iterdir()}
        for source in [raw, vmx, xml, archive, *loose]:
            request = os.fsencode(source)
            compare("import-review", request, cwd=root)
            for mode in ("import-machine", "import-packed"):
                configs = []
                for program in PROGRAMS:
                    target = root / program.name / mode / source.suffix
                    target.mkdir(parents=True)
                    if source == raw:
                        (target / raw.stem).mkdir()
                    (out, err), _ = run(program, mode, request, target)
                    saved = Path(os.fsdecode(out))
                    if err or saved.parent.parent != target or not saved.is_file():
                        raise ValueError(f"Unexpected import destination {saved} {err!r}")
                    shutil.copyfile(saved, target / "saved.ftvm")
                    config = json.loads(run(PROGRAMS[0], "snapshot-config", b"", target)[0][0])
                    identity = uuid.UUID(config.pop("id")).hex
                    for nic in config["nics"]:
                        del nic["mac"]
                    configs.append(config)
                    expected = {saved.name}
                    for image in config["disks"]:
                        expected.add(image["file"])
                        reference = raw if source == raw or source in loose or image["id"] == "disk1" else disk
                        converted = saved.parent / image["file"]
                        if mode == "import-packed":
                            expected.add(image["compressed"])
                            converted = target / (image["id"] + ".qcow2")
                            export = "\0".join([identity, image["id"], str(converted)]).encode()
                            shutil.copyfile(saved, saved.parent / "saved.ftvm")
                            result, _ = run(PROGRAMS[1], "export", export, saved.parent)
                            if result != (b"", b""):
                                raise ValueError(f"Cannot read compressed import {result}")
                            (saved.parent / "saved.ftvm").unlink()
                            (saved.parent / ".saved.ftvm.lock").unlink(missing_ok=True)
                        subprocess.run(["qemu-img", "compare", "-q", "-f", reference.suffix[1:], "-F", "qcow2",
                                        reference, converted], check=True, timeout=30)
                    if mode == "import-packed" and program == PROGRAMS[0] and (saved.parent / "emupilot.sock").is_socket():
                        expected.add("emupilot.sock")
                    if expected != {p.name for p in saved.parent.iterdir()}:
                        raise ValueError(f"Unexpected {program.name} files after {mode} for {source.name}")
                if configs[0] != configs[1]:
                    raise ValueError({k: [c.get(k) for c in configs] for k in configs[0].keys() | configs[1].keys()
                                      if configs[0].get(k) != configs[1].get(k)})
        if any(p.read_bytes() != data for p, data in originals.items()):
            raise ValueError("Import changed the source")
        target = root / "rejected"
        target.mkdir()
        layer = root / "layer.qcow2"
        subprocess.run(["qemu-img", "create", "-q", "-f", "qcow2", "-b", raw.name, "-F", "raw", layer],
                       cwd=root, check=True, timeout=30)
        (root / "alias.raw").symlink_to(raw)
        vmx.write_text(originals[vmx].decode().replace("2048", "0"))
        proc = subprocess.run([PROGRAMS[1], "import-machine"], input=os.fsencode(vmx), cwd=target,
                              capture_output=True, timeout=30)
        if proc.returncode <= 0 or any(target.iterdir()):
            raise ValueError("Invalid memory was accepted")
        for name in ["missing.raw", "../outside.raw", "alias.raw", layer.name]:
            xml.write_text(originals[xml].decode().replace(raw.name, name))
            for mode in ("import-machine", "import-packed"):
                proc = subprocess.run([PROGRAMS[1], mode], input=os.fsencode(xml), cwd=target,
                                      capture_output=True, timeout=30)
                if proc.returncode <= 0 or any(target.iterdir()):
                    raise ValueError(f"{mode} did not reject and clean up {name}")


def check_packed_delete(program):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for shared in (False, True):
            if run(PROGRAMS[1], "packed", b"", root)[0] != (b"", b""):
                raise ValueError("Could not create compressed deletion fixture")
            folder = root / "disposable"
            (root / "Custom VM").rename(folder)
            saved = folder / "saved.ftvm"
            (folder / "Custom VM.ftvm").rename(saved)
            config = json.loads(saved.read_bytes())
            key = uuid.UUID(config["id"]).hex
            (root / ".deletion-fixture").write_text(key)
            disk = config["disks"][0]
            base = folder / disk["compressed"]
            extra = folder / "other.qcow2"
            if shared:
                shutil.copyfile(folder / disk["file"], extra)
            before = base.read_bytes()
            result, _ = run(program, "delete-fixture", key.encode(), root)
            if result != (b"", b"") or saved.exists() or (folder / disk["file"]).exists():
                raise ValueError(f"{program.name} failed packed delete {result!r}")
            if shared:
                if base.read_bytes() != before or not extra.exists():
                    raise ValueError("Removed a shared compressed base")
            elif folder.exists():
                raise ValueError(f"Packed delete left {[p.name for p in folder.iterdir()]}")

    if program != PROGRAMS[1]:
        return
    for case in ("unrelated", "symlink", "formatted", "truncated", "linked-config"):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            run(program, "packed", b"", root)
            folder = root / "disposable"
            (root / "Custom VM").rename(folder)
            saved = folder / "saved.ftvm"
            (folder / "Custom VM.ftvm").rename(saved)
            config = json.loads(saved.read_bytes())
            key = uuid.UUID(config["id"]).hex
            (root / ".deletion-fixture").write_text(key)
            disk = config["disks"][0]
            base = folder / disk["compressed"]
            extra = folder / "other.qcow2"
            before = base.read_bytes()
            if case == "symlink":
                other = root / "outside.qcow2"
                shutil.copyfile(folder / disk["file"], other)
                extra.symlink_to(other)
            elif case == "formatted":
                ident = str(uuid.UUID(bytes=before[16:32])).upper()
                address = f"nbd+unix:///{ident}?socket=emupilot.sock"
                subprocess.run(["qemu-img", "create", "-q", "-u", "-f", "qcow2", "-b", address,
                                "-F", "raw", extra, "2G"], check=True, timeout=30)
            elif case == "truncated":
                extra.write_bytes(b"QFI\xfb")
            else:
                config["id"] = str(uuid.uuid4())
                config["name"] = "Other"
                config["disks"][0]["file"] = extra.name
                if case == "unrelated":
                    del config["disks"][0]["compressed"]
                (folder / "Other.ftvm").write_text(json.dumps(config))
            result, _ = run(program, "delete-fixture", key.encode(), root)
            if result != (b"", b"") or saved.exists() or base.exists() != (case != "unrelated"):
                raise ValueError(f"Unexpected compressed deletion in {case}: {result}")
            if base.exists() and base.read_bytes() != before:
                raise ValueError(f"Changed shared base in {case}")


def compare_deletions():
    for program in PROGRAMS:
        check_packed_delete(program)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            run(PROGRAMS[0], "create", b"", root)
            config = next(c for c in (json.loads(p.read_bytes()) for p in root.glob("*.ftvm"))
                          if c["guest"] == "alpine-x64")
            key = uuid.UUID(config["id"]).hex
            (root / ".deletion-fixture").write_text(key)
            folder = root / "disposable"
            folder.mkdir()
            external = root / "external.raw"
            external.write_bytes(b"shared data")
            config["disks"] = [dict(id="disk0", bus="virtio", file="disk.brimg"),
                               dict(id="disk1", bus="virtio", file=str(external), independent=True)]
            config["options"]["board"] = dict(firmware=None, identity={}, old_pc=False, all_levels=False,
                                              acpi_tables=["board.aml", "acpi.ftvm", "board.ftvm", "absent"], config_files={})
            prior = dict(config, disks=[dict(id="disk0", bus="virtio", file="old.qcow2")])
            clone = root / "linked.ftvm"
            clone.write_bytes(b"linked")
            snap = dict(id=str(uuid.uuid4()), name="Before", config=prior, created="2025-01-01T00:00:00Z",
                        disks={"disk0": "frozen.qcow2"}, memory="before.vmsn", nvram="old.nvram", clones=[str(clone.resolve())])
            config.update(saved_state=dict(file="suspended.vmss", shared=False), setup_volume="install.img",
                          snapshots=dict(items=[snap], current=snap["id"]))
            saved = folder / "saved.ftvm"
            saved.write_text(json.dumps(config))
            for name in ["disk.brimg", "old.qcow2", "frozen.qcow2", "board.aml", "acpi.ftvm", "before.vmsn", "old.nvram",
                         "suspended.vmss", "install.img", "saved.nvram", "emupilot-workstation.log",
                         "emupilot-workstation-previous.log", "agents.log", "agents-previous.log", "personal.txt"]:
                (folder / name).write_bytes(b"test")
            with (folder / "acpi.ftvm").open("ab") as board:
                board.truncate(17 << 20)
            (folder / "board.ftvm").write_text(json.dumps({"table": "x" * (17 << 20)}))
            (folder / "captures/nested").mkdir(parents=True)
            (folder / "captures/nested/frame.png").write_bytes(b"frame")
            (folder / "captures/external").symlink_to(root, target_is_directory=True)
            def remove():
                return run(program, "delete-fixture", key.encode(), root)[0]
            before = set(folder.rglob("*"))
            expected = f"The linked clone '{clone.resolve()}' depends on this virtual machine. Delete it first."
            if remove() != (expected.encode(), b"") or set(folder.rglob("*")) != before:
                raise ValueError("Machine deletion failed to protect a linked clone")
            clone.unlink()
            result = remove()
            left = {p.name for p in folder.iterdir()}
            if result != (b"", b"") or left != {"personal.txt"} or external.read_bytes() != b"shared data":
                raise ValueError(f"Machine deletion mismatch for {program.name} {result!r} {left!r}")
            (folder / "personal.txt").unlink()
            saved.write_text(json.dumps(config))
            if program == PROGRAMS[1]:
                (folder / "disk.brimg").write_bytes(bytes(4096) + b"EPBRDISK")
                if remove() != (b"Deleting compressed disks is unavailable.", b"") or not saved.exists():
                    raise ValueError("Packed disk with secondary header was deleted")
                (folder / "disk.brimg").unlink()
                (folder / "acpi.ftvm").write_bytes(saved.read_bytes())
                if remove() != (b"A machine configuration cannot be deleted as an attached disk.", b"") or not saved.exists():
                    raise ValueError("Attached configuration was deleted")
                (folder / "acpi.ftvm").unlink()
                changed = run(program, "stale-delete-fixture", key.encode(), root)[0]
                if changed != (b"The machine file changed. Reopen it before deleting.", b"") or not saved.exists():
                    raise ValueError("A stale machine deletion plan was accepted")
            (folder / "board.aml").mkdir()
            result = remove()
            expected = f"Some files could not be deleted:\n{(folder / 'board.aml').resolve()}"
            if result != (expected.encode(), b"") or saved.exists() or not (folder / "board.aml").is_dir():
                raise ValueError(f"Unexpected partial machine deletion result {result!r}")
            (folder / "board.aml").rmdir()
            saved.write_text(json.dumps(config))
            if remove() != (b"", b"") or folder.exists():
                raise ValueError("Empty machine folder left behind")


def compare_clones():
    """Clone a powered-off machine without inheriting the source disk chain."""
    results = []
    for program in PROGRAMS:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            run(PROGRAMS[0], "create", b"", root)
            profile = next(c for c in (json.loads(p.read_bytes()) for p in root.glob("*.ftvm"))
                           if c["guest"] == "alpine-x64")
            profile.update(id="b9fd7363-8341-41d8-93bb-99a972fa1787", name="Original",
                           disks=[dict(id="disk0", bus="virtio", file="active.qcow2", independent=False),
                                  dict(id="disk1", bus="virtio", file="other.raw", independent=True)],
                           setup_volume="install.img", future={"opaque": 2**64 - 1})
            profile["options"]["board"] = dict(firmware=None, identity={}, old_pc=False, all_levels=False,
                                               acpi_tables=["table.aml", "missing.aml", "directory"],
                                               config_files={"opt/a": "shared.bin", "opt/b": "shared.bin"})
            saved = root / "saved.ftvm"
            saved.write_text(json.dumps(profile))
            key = uuid.UUID(profile["id"]).hex
            name = "Copie 雪"
            def clone(label, kind="full", identity=key, snapshot_id=None):
                fields = [identity, label, kind]
                if snapshot_id:
                    fields.append(snapshot_id)
                (out, err), _ = run(program, "clone", "\0".join(fields).encode(), root)
                if err:
                    raise ValueError(f"Clone diagnostics {err!r}")
                return out.decode()

            def img(*args):
                return subprocess.check_output(["qemu-img", *args], cwd=root, timeout=30)

            img("create", "-q", "-f", "qcow2", "base.qcow2", "4M")
            subprocess.run(["qemu-io", "-c", "write -P 63 0 4096", "base.qcow2"], cwd=root,
                           capture_output=True, check=True, timeout=30)
            img("create", "-q", "-f", "qcow2", "-F", "qcow2", "-b", "base.qcow2", "active.qcow2")
            (root / "other.raw").write_bytes(b"independent data" * 65536)
            (root / "saved.nvram").write_bytes(b"firmware state")
            (root / "install.img").write_bytes(b"private setup")
            (root / "directory").mkdir()
            (root / "acpi").write_bytes(b"table")
            (root / "table.aml").symlink_to("acpi")
            with (root / "shared.bin").open("wb") as data:
                data.seek(64 * 1024 * 1024)
                data.write(b"tail")
            if program == PROGRAMS[1] and clone(name, identity="0" * 32) != "The virtual machine identity changed.":
                raise ValueError("Cloned a machine after its identity changed")
            saved.write_text(json.dumps(dict(profile, saved_state=dict(file="state.vmsn", shared=False))))
            if clone(name) != "Choose a snapshot to clone, or power off the virtual machine first.":
                raise ValueError("Accepted a suspended machine")
            saved.write_text(json.dumps(profile))
            if clone(name, "linked") != "Choose a snapshot to clone, or power off the virtual machine first.":
                raise ValueError("Linked clone accepted without a snapshot")
            if clone(name) != "ok":
                raise ValueError(f"Could not clone with {program.name}")
            output = root / name
            expected = {f"{name}.ftvm", f"{name}.qcow2", f"{name}-disk1.qcow2", f"{name}.nvram", "shared.bin", "table.aml"}
            if {p.name for p in output.iterdir()} != expected:
                raise ValueError("Clone file set differs")
            for old, new in [("saved.nvram", f"{name}.nvram"), ("table.aml", "table.aml"), ("shared.bin", "shared.bin")]:
                if (output / new).is_symlink() or not filecmp.cmp(root / old, output / new, shallow=False):
                    raise ValueError("Cloned firmware or board file mismatch")
            raw = (output / f"{name}.ftvm").read_bytes()
            if run(PROGRAMS[0], "problems", raw, output)[0] != (b"", b""):
                raise ValueError("Rust rejected the clone")
            config = json.loads(raw)
            ident = uuid.UUID(config.pop("id"))
            if ident.version != 4 or ident.hex == key or config["name"] != name:
                raise ValueError("Cloned machine identity was not renewed")
            for before, after in zip(profile["nics"], config["nics"], strict=True):
                mac = after.pop("mac")
                if mac == before["mac"] or not re.fullmatch("52:54:00(:[0-9a-f]{2}){3}", mac):
                    raise ValueError("Clone did not renew the network address")
            for before, after in zip(profile["disks"], config["disks"], strict=True):
                path = output / after["file"]
                img("compare", "-q", before["file"], path)
                if "backing-filename" in json.loads(img("info", "--output=json", path)):
                    raise ValueError("Full clone still depends on its parent")
            if clone(name) == "ok" or (output / f"{name}.ftvm").read_bytes() != raw:
                raise ValueError("Existing clone was overwritten")
            snap_id = "a68fa049-be43-4366-8dcf-25d8794873e6"
            frozen = dict(profile, description="Before the change", setup_volume=None)
            snapshot = dict(id=snap_id, name="Before", created="2025-01-01T00:00:00Z", config=frozen,
                            disks={"disk0": "base.qcow2"}, nvram="before.nvram", clones=[])
            state = dict(profile, snapshots=dict(current=snap_id, items=[snapshot]))
            (root / "before.nvram").write_bytes(b"earlier firmware state")
            saved.write_text(json.dumps(state))
            subprocess.run(["qemu-io", "-c", "write -P 42 0 4096", "active.qcow2"], cwd=root,
                           capture_output=True, check=True, timeout=30)
            if clone("Gone", "full", snapshot_id="00000000-0000-0000-0000-000000000000") != "The snapshot no longer exists.":
                raise ValueError("Missing snapshot was accepted")
            for label, kind in [("Separate", "full"), ("Linked", "linked")]:
                outcome = clone(label, kind, snapshot_id=snap_id)
                if outcome != "ok":
                    raise ValueError(f"Snapshot clone with {program.name} failed {outcome}")
                folder = root / label
                path = folder / f"{label}.ftvm"
                restored = json.loads(path.read_bytes())
                if restored["description"] != "Before the change" or restored.get("snapshots", {}).get("items"):
                    raise ValueError("Clone did not use the selected snapshot configuration")
                if (folder / f"{label}.nvram").read_bytes() != b"earlier firmware state":
                    raise ValueError("Snapshot clone used current firmware state")
                for disk, source in zip(restored["disks"], ["base.qcow2", "other.raw"], strict=True):
                    copy = folder / disk["file"]
                    img("compare", "-q", source, copy)
                    base = json.loads(img("info", "--output=json", copy)).get("backing-filename")
                    expected_base = str((root / source).resolve()) if kind == "linked" and source == "base.qcow2" else None
                    if base != expected_base:
                        raise ValueError(f"Incorrect backing file {base!r}, expected {expected_base!r}")
                clones = json.loads(saved.read_bytes())["snapshots"]["items"][0].get("clones", [])
                if clones != ([str(path.resolve())] if kind == "linked" else []):
                    raise ValueError("Snapshot clone registration differs")
            before_failure = saved.read_bytes()
            (root / "other.raw").rename(root / "hidden.raw")
            if (clone("Broken", "linked", snapshot_id=snap_id) == "ok" or (root / "Broken").exists()
                    or saved.read_bytes() != before_failure):
                raise ValueError("Failed linked clone left output or changed the snapshot")
            (root / "hidden.raw").rename(root / "other.raw")
            saved.write_text(json.dumps(profile))
            board = profile["options"]["board"]
            board["config_files"] = {"opt/a": "Collision.nvram"}
            (root / "Collision.nvram").write_bytes(b"board data")
            saved.write_text(json.dumps(profile))
            if clone("Collision") != "ok" or (root / "Collision/Collision.nvram").read_bytes() != b"board data":
                raise ValueError("Board file did not take precedence over copied NVRAM")
            if (root / "collision.nvram").exists():
                board["config_files"] = {"opt/a": "alias.nvram", "opt/b": "ALIAS.nvram"}
                (root / "alias.nvram").write_bytes(b"aliased board data")
                saved.write_text(json.dumps(profile))
                if clone("Alias") != "ok" or (root / "Alias/Alias.nvram").read_bytes() != b"aliased board data":
                    raise ValueError("Case-insensitive board file collision differs")
                board["config_files"] = {"opt/a": "Collision.nvram"}
                saved.write_text(json.dumps(profile))
            if program == PROGRAMS[1]:
                # A board file may not overwrite a disk that Blood just converted.
                board["config_files"] = {"opt/a": "Conflict.qcow2"}
                (root / "Conflict.qcow2").write_bytes(b"board data")
                saved.write_text(json.dumps(profile))
                if clone("Conflict") == "ok" or (root / "Conflict").exists():
                    raise ValueError("Clone did not roll back after board file conflict")
                board["config_files"] = {"opt/a": "Collision.nvram"}
                saved.write_text(json.dumps(profile))
            (root / "other.raw").unlink()
            if clone("Incomplete") == "ok" or (root / "Incomplete").exists():
                raise ValueError("Failed clone left a partial copy")
            if json.loads(saved.read_bytes()) != profile:
                raise ValueError("Cloning changed the source configuration")
            results.append(config)
    if results[0] != results[1]:
        raise ValueError(f"Clone configuration differs from Rust {results}")


def compare_configured_raw(profile):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        key = uuid.UUID(profile["id"]).hex.encode()
        for program in PROGRAMS:
            folder = root / program.name
            folder.mkdir()
            for suffix in ("raw", "img"):
                source = folder / f"Contents.{suffix}"
                config = dict(profile, disks=[dict(id="disk0", file=source.name, bus="virtio")])
                saved = folder / "saved.ftvm"
                saved.write_text(json.dumps(config))
                # A complete image within the guest must remain opaque on the host.
                subprocess.run(["qemu-img", "create", "-q", "-f", "qcow2", source, "1M"],
                               check=True, capture_output=True, timeout=30)
                original = source.read_bytes().ljust(3 * 1024 * 1024 + 1536, b"z")
                source.write_bytes(original)
                for mode in ("export", "compress-disk", "decompress-disk"):
                    if mode == "export":
                        target = folder / "out.qcow2"
                        request = "\0".join([key.decode(), "disk0", str(target)]).encode()
                    else:
                        request = key
                    if run(program, mode, request, folder)[0] != (b"", b""):
                        raise ValueError(f"{program.name} rejected configured raw contents during {mode}")
                    measured = []
                    for reader in PROGRAMS:
                        data, errors = run(reader, "disk-usage", key, folder)[0]
                        if errors:
                            raise ValueError(f"{reader.name} emitted disk diagnostics {errors!r}")
                        measured.append(json.loads(data))
                    if measured[0] != measured[1] or measured[0]["compressed"] != (mode == "compress-disk"):
                        raise ValueError(f"Disk usage differs after {mode} for {suffix}: {measured}")
                    if mode == "compress-disk":
                        continue
                    if mode == "decompress-disk":
                        target = folder / json.loads(saved.read_bytes())["disks"][0]["file"]
                    actual = root / "actual.raw"
                    subprocess.run(["qemu-img", "convert", "-f", "qcow2", "-O", "raw", target, actual],
                                   capture_output=True, check=True, timeout=30)
                    if actual.read_bytes() != original:
                        raise ValueError(f"{program.name} reinterpreted guest bytes during {mode}")
                    target.unlink()
                    actual.unlink()


def compare_disk_compaction(profile):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        key = uuid.UUID(profile["id"]).hex.encode()
        expected = root / "expected.raw"
        expected.write_bytes(bytes(8 << 20) + bytes([0x57]) * 65536)
        reports = []
        for program in PROGRAMS:
            folder = root / program.name
            folder.mkdir()
            disk = folder / "Data.qcow2"
            saved = folder / "saved.ftvm"
            config = dict(profile, disks=[dict(id="disk0", file=disk.name, bus="virtio")])
            saved.write_text(json.dumps(config))
            reserved = disk.with_suffix(".qcow2.compact")
            reserved.write_bytes(b"keep this file")

            def qemu(*args):
                return subprocess.check_output(args, cwd=folder, stderr=subprocess.PIPE, timeout=30)

            def used():
                return json.loads(qemu("qemu-img", "info", "--output=json", disk))["actual-size"]

            qemu("qemu-img", "create", "-q", "-f", "qcow2", disk, str(expected.stat().st_size))
            qemu("qemu-io", "-f", "qcow2", "-c", "write -P 0 0 8M", "-c", "write -P 0x57 8M 64k", disk)
            before = used()
            out, err = run(program, "compact-disk", key, folder)[0]
            report = json.loads(out)
            after = used()
            if (err or before <= after or report != dict(disk="disk0", bytes_before=before,
                                                        bytes_after=after, bytes_saved=before - after)):
                raise ValueError(f"Incorrect compaction savings for {program.name}: {out!r} {err!r}")
            qemu("qemu-img", "compare", "-q", "-f", "qcow2", "-F", "raw", disk, expected)
            if reserved.read_bytes() != b"keep this file":
                raise ValueError(f"{program.name} modified a separate file during compaction")
            reports.append(report)

            qemu("qemu-img", "snapshot", "-c", "internal", disk)
            snapshot_image = disk.read_bytes()
            out, err = run(program, "compact-disk", key, folder)[0]
            if err or b"snapshots" not in out or disk.read_bytes() != snapshot_image:
                raise ValueError(f"{program.name} ignored an internal snapshot: {out!r} {err!r}")
        if reports[0] != reports[1]:
            raise ValueError(f"Compaction savings differ: {reports}")


def compare_compaction_admission(profile):
    # Keep QEMU socket paths short enough on macOS.
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        root = Path(tmp)
        marker = root / "converting"
        release = root / "finish"
        tools = root / "tools"
        tools.mkdir()
        shim = tools / "qemu-img"
        shim.write_text(f"""#!{sys.executable}
import os, sys, time
from pathlib import Path
if sys.argv[1] == "convert":
    Path({str(marker)!r}).touch()
    deadline = time.monotonic() + 30
    while not Path({str(release)!r}).exists():
        if time.monotonic() >= deadline:
            sys.exit("compaction fixture timed out")
        time.sleep(0.02)
real = {shutil.which("qemu-img")!r}
os.execv(real, [real, *sys.argv[1:]])
""")
        shim.chmod(0o700)
        env = dict(os.environ, PATH=str(tools) + os.pathsep + os.environ["PATH"], EMUPILOT_QEMU_BIN=str(tools))
        for index, program in enumerate(PROGRAMS):
            launcher = PROGRAMS[1 - index]
            for packed in (False, True):
                folder = root / f"{program.name}-{packed}"
                folder.mkdir()
                disk = folder / "Data.qcow2"
                # Copy the machine file into a second library to make a path lock
                # insufficient. Both launchers still see the same VM UUID.
                other = root / f"{launcher.name}-{packed}-launch"
                other.mkdir()
                key = uuid.uuid4()
                config = dict(profile, id=str(key), accel="emulated", memory_mib=256, sound=False, nics=[],
                              disks=[dict(id="disk0", file=disk.name, bus="ide")])
                saved = folder / "saved.ftvm"
                saved.write_text(json.dumps(config))

                def qemu(*args):
                    return subprocess.check_output(args, cwd=folder, stderr=subprocess.PIPE, timeout=30)

                qemu("qemu-img", "create", "-q", "-f", "qcow2", disk, "16M")
                qemu("qemu-io", "-f", "qcow2", "-c", "write -P 0 0 8M", "-c", "write -P 0x57 8M 64k", disk)
                key = key.hex.encode()
                if packed:
                    if run(program, "compress-disk", key, folder)[0] != (b"", b""):
                        raise ValueError(f"{program.name} could not create the packed compaction fixture")
                    address = json.loads(qemu("qemu-img", "info", "--output=json", disk))["backing-filename"]
                    qemu("qemu-img", "rebase", "-u", "-b", "", disk)
                    qemu("qemu-io", "-f", "qcow2", "-c", "write -P 0x44 0 5M", disk)
                    qemu("qemu-img", "rebase", "-u", "-F", "raw", "-b", address, disk)
                # An otherwise launchable disk keeps QEMU image locking out of
                # the verdict. The UUID reservation must be what refuses launch.
                qemu("qemu-img", "create", "-q", "-f", "qcow2", other / disk.name, "16M")
                (other / "saved.ftvm").write_text(json.dumps(config))
                ready = run(launcher, "launch-fixture", key, other)[0]
                if ready != (b"launched", b""):
                    raise ValueError(f"{launcher.name} could not launch the admission fixture: {ready}")

                marker.unlink(missing_ok=True)
                release.unlink(missing_ok=True)
                with subprocess.Popen([program, "compact-disk"], cwd=folder, env=env, stdin=subprocess.PIPE,
                                      stdout=subprocess.PIPE, stderr=subprocess.PIPE) as job:
                    try:
                        job.stdin.write(key)
                        job.stdin.close()
                        deadline = time.monotonic() + 20
                        while not marker.exists() and job.poll() is None and time.monotonic() < deadline:
                            time.sleep(0.02)
                        if not marker.exists():
                            raise ValueError(f"{program.name} did not start conversion ({packed=})")
                        reply = run(launcher, "launch-fixture", key, other)[0]
                        if reply != (b"The virtual machine is already running or starting.", b""):
                            raise ValueError(f"{launcher.name} bypassed {program.name}'s reservation ({packed=}): {reply}")
                    finally:
                        release.touch()
                        job.wait(timeout=35)
                    report, err = job.stdout.read(), job.stderr.read()
                if job.returncode or err or json.loads(report)["bytes_saved"] <= 0:
                    raise ValueError(f"{program.name} did not finish compaction ({packed=}): {report!r} {err!r}")
                ready = run(launcher, "launch-fixture", key, other)[0]
                if ready != (b"launched", b""):
                    raise ValueError(f"{launcher.name} could not launch after compaction ({packed=}): {ready}")


def compare_store_changes(profile):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        key = uuid.UUID(profile["id"]).hex.encode()
        for program in PROGRAMS:
            folder = root / program.name
            folder.mkdir()
            source = folder / "Data.qcow2"
            base = folder / "Data.brimg"
            saved = folder / "saved.ftvm"
            saved.write_text(json.dumps(dict(profile, disks=[dict(id="disk0", file=source.name, bus="virtio")])))
            raw = root / "expected.raw"
            raw.write_bytes(bytes([87]) * 65536 + bytes(8 * 1024 * 1024) + bytes([45]) * 65536)

            def tool(*args):
                return subprocess.check_output(args, cwd=folder, stderr=subprocess.PIPE, timeout=30)

            def store(reject=False):
                out, err = run(program, "store-changes", key, folder)[0]
                if err or bool(out) != reject:
                    raise ValueError(f"Unexpected fold result for {program.name}: {out!r} {err!r}")

            tool("qemu-img", "convert", "-f", "raw", "-O", "qcow2", raw, source)
            if run(program, "compress-disk", key, folder)[0] != (b"", b""):
                raise ValueError("Could not create disk for folding")
            committed = saved.read_bytes()
            before = base.read_bytes()
            overlay = source.read_bytes()
            store()
            if base.read_bytes() != before or source.read_bytes() != overlay:
                raise ValueError("Small overlays should wait")
            address = json.loads(tool("qemu-img", "info", "--output=json", source))["backing-filename"]
            tool("qemu-img", "rebase", "-u", "-b", "", source)
            tool("qemu-io", "-f", "qcow2", "-c", "write -P 99 65536 5242880", source)
            tool("qemu-img", "rebase", "-u", "-F", "raw", "-b", address, source)
            with raw.open("r+b") as stream:
                stream.seek(65536)
                stream.write(bytes([99]) * 5242880)
            dirty = source.read_bytes()
            if program == PROGRAMS[1]:
                shim = folder / "qemu-img"
                marker = folder / "copy-running"
                shim.write_text(f"""#!{sys.executable}
import os, sys, time
from pathlib import Path
if sys.argv[1] == "convert":
    Path({str(marker)!r}).touch()
    time.sleep(45)
real = {shutil.which("qemu-img")!r}
os.execv(real, [real, *sys.argv[1:]])
""")
                shim.chmod(0o700)
                result = subprocess.run([program, "cancel-storage"], cwd=folder, capture_output=True, check=True,
                                        input=key, timeout=20, env=dict(os.environ, PATH=str(folder) + os.pathsep + os.environ["PATH"]))
                shim.unlink()
                if (result.stdout or result.stderr or not marker.exists() or source.read_bytes() != dirty
                        or base.read_bytes() != before or list(folder.glob(".fold-*"))):
                    raise ValueError("Storage cancellation did not preserve the original pair")
            dependent = folder / "Other.qcow2"
            shutil.copyfile(source, dependent)
            store(True)
            dependent.unlink()
            if source.read_bytes() != dirty or base.read_bytes() != before:
                raise ValueError("Folding changed a shared base")
            store()
            if (saved.read_bytes() != committed or base.read_bytes() == before or source.stat().st_size >= 4194304
                    or json.loads(tool("qemu-img", "info", "--output=json", source))["backing-filename"] != address):
                raise ValueError("Fold did not preserve the backing address and reset the overlay")

            def verify():
                target = root / f"{program.name}.qcow2"
                request = "\0".join([key.decode(), "disk0", str(target)]).encode()
                if run(PROGRAMS[0], "export", request, folder)[0] != (b"", b""):
                    raise ValueError("Rust could not read the folded disk")
                tool("qemu-img", "compare", "-q", target, raw)
                target.unlink()

            verify()
            if program == PROGRAMS[1]:
                # Simulate an interruption after replacing the base, with the old overlay still present.
                source.write_bytes(dirty)
                verify()
                store()
                verify()
                if list(folder.glob(".fold-*")):
                    raise ValueError("Folding leaked temporary data")


def compare_conversion_formats(profile):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        raw = root / "reference.raw"
        raw.write_bytes(random.Random(234).randbytes(131072) + bytes(1966080))
        for extension, fmt in (("raw", "raw"), ("IMG", "raw"), ("vdi", "vdi"),
                               ("vmdk", "vmdk"), ("vhdx", "vhdx"), ("qcow2", "qcow2")):
            for external in (True, False):
                if not external and fmt == "qcow2":
                    continue
                for program in PROGRAMS:
                    folder = root / f"{extension}-{external}-{program.name}"
                    folder.mkdir()
                    source = (root if external else folder) / f"Data.{extension}"
                    subprocess.run(["qemu-img", "convert", "-O", fmt, raw, source],
                                   capture_output=True, check=True, timeout=30)
                    digest = hashlib.sha256(source.read_bytes()).digest()
                    collision = folder / "Data.qcow2"
                    collision.write_bytes(b"existing")
                    disk = dict(id="disk0", file=str(source) if external else source.name, bus="virtio")
                    key = uuid.UUID(profile["id"]).hex.encode()
                    saved = folder / "saved.ftvm"
                    saved.write_text(json.dumps(dict(profile, disks=[disk])))
                    out, err = run(program, "compress-disk", key, folder)[0]
                    if out or err:
                        raise ValueError(f"{folder.name} could not compress disk: {out!r} {err!r}")
                    result = json.loads(saved.read_bytes())["disks"][0]
                    if result["file"] != "Data-2.qcow2" or result["compressed"] != "Data.brimg":
                        raise ValueError(f"{folder.name} selected unexpected names {result}")
                    if external != source.exists() or (external and hashlib.sha256(source.read_bytes()).digest() != digest):
                        raise ValueError(f"{folder.name} lost external data or leaked an unused local disk")
                    if run(program, "decompress-disk", key, folder)[0] != (b"", b""):
                        raise ValueError(f"{folder.name} could not decompress disk")
                    subprocess.run(["qemu-img", "compare", "-q", folder / result["file"], raw],
                                   capture_output=True, check=True, timeout=30)
                    if collision.read_bytes() != b"existing" or list(folder.glob(".convert-*")):
                        raise ValueError(f"{folder.name} replaced an unrelated disk or leaked staging files")


def compare_conversion_conflicts(profile):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        key = uuid.UUID(profile["id"]).hex.encode()
        for case in ("shared", "source", "settings", "base", "overlay"):
            for program in (PROGRAMS if case == "shared" else PROGRAMS[1:]):
                folder = root / f"{program.name}-{case}"
                folder.mkdir()
                source = folder / "Data.raw"
                source.write_bytes(bytes(range(256)) * 1024)
                original = source.read_bytes()
                config = dict(profile, disks=[dict(id="disk0", file=source.name, bus="virtio")])
                saved = folder / "saved.ftvm"
                saved.write_text(json.dumps(config))
                before = saved.read_bytes()
                base = folder / "Data.brimg"
                overlay = folder / "Data.qcow2"
                if case == "shared":
                    sibling = folder / "Other.ftvm"
                    sibling.write_text(json.dumps(dict(config, id=str(uuid.uuid4()))))
                    if run(program, "compress-disk", key, folder)[0] != (b"", b""):
                        raise ValueError(f"{program.name} could not copy a shared raw disk")
                    if source.read_bytes() != original or not base.is_file() or not overlay.is_file():
                        raise ValueError(f"{program.name} damaged a shared source")
                    continue
                changed = dict(source=source, settings=saved, base=base, overlay=overlay)[case]
                shim = folder / "qemu-img"
                shim.write_text(f"""#!{sys.executable}
import subprocess, sys
from pathlib import Path
subprocess.run([{shutil.which('qemu-img')!r}, *sys.argv[1:]], check=True)
if sys.argv[1] == "create":
    Path({str(changed)!r}).write_bytes(b"changed")
""")
                shim.chmod(0o700)
                result = subprocess.run([program, "compress-disk"], cwd=folder, capture_output=True, check=True,
                                        input=key, timeout=30, env=dict(os.environ, PATH=str(folder) + os.pathsep + os.environ["PATH"]))
                if (result.stderr or not result.stdout or changed.read_bytes() != b"changed"
                        or (case != "settings" and saved.read_bytes() != before)
                        or (case != "source" and source.read_bytes() != original)
                        or (case != "base" and base.exists()) or (case != "overlay" and overlay.exists())
                        or list(folder.glob(".convert-*"))):
                    raise ValueError(f"Conversion mishandled concurrent change to {case}")


def compare_disk_conversion(profile):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for program in PROGRAMS:
            folder = root / program.name
            folder.mkdir()
            disk = dict(id="disk0", file="Data café.qcow2", bus="virtio")
            config = dict(profile, disks=[disk])
            key = uuid.UUID(config["id"]).hex.encode()
            saved = folder / "saved.ftvm"
            saved.write_text(json.dumps(config))
            source = folder / disk["file"]
            duplicate = folder / "Data café.brimg"
            duplicate.write_bytes(b"keep")
            raw = root / "data.raw"
            raw.write_bytes(bytes(range(256)) * 1024 + bytes(131072) + random.Random(414).randbytes(131072))

            def tool(*args):
                subprocess.run(args, cwd=folder, check=True, capture_output=True, timeout=30)

            def convert(mode, reject=False):
                (out, err), _ = run(program, mode + "-disk", key, folder)
                if err or bool(out) != reject:
                    raise ValueError(f"Unexpected {mode} result from {program.name}: {out!r} {err!r}")

            tool("qemu-img", "convert", "-f", "raw", "-O", "qcow2", raw, source)
            original = source.read_bytes()
            shared = folder / "Other.ftvm"
            shared.write_text(json.dumps(dict(config, id=str(uuid.uuid4()))))
            convert("compress", True)
            shared.unlink()
            if source.read_bytes() != original:
                raise ValueError("Compression changed a shared disk")
            if program == PROGRAMS[1]:
                before = saved.read_bytes()
                # Interrupt conversion before publication. The original pair must survive.
                shim = folder / "qemu-img"
                shim.write_text(f"""#!{sys.executable}
import os, sys
from pathlib import Path
if sys.argv[1] == "convert":
    Path("failed-convert").touch()
    sys.exit(1)
real = {shutil.which("qemu-img")!r}
os.execv(real, [real, *sys.argv[1:]])
""")
                shim.chmod(0o700)
                failed = subprocess.run([program, "compress-disk"], cwd=folder, capture_output=True, check=True,
                                        input=key, timeout=30, env=dict(os.environ, PATH=str(folder) + os.pathsep + os.environ["PATH"]))
                shim.unlink()
                if (failed.stderr or not failed.stdout or not (folder / "failed-convert").exists()
                        or saved.read_bytes() != before or source.read_bytes() != original
                        or list(folder.glob(".convert-*"))):
                    raise ValueError("Failed conversion changed a source or leaked staging files")
                child = folder / "child.qcow2"
                tool("qemu-img", "create", "-q", "-f", "qcow2", "-F", "qcow2", "-b", source.name, child)
                convert("compress", True)
                child.unlink()
                if saved.read_bytes() != before or source.read_bytes() != original:
                    raise ValueError("Compression modified a disk with a dependent overlay")
            convert("compress")
            packed = json.loads(saved.read_bytes())["disks"][0]
            if packed["file"] != source.name or packed["compressed"] != "Data café-2.brimg":
                raise ValueError(f"Wrong compressed filenames: {packed}")
            target = root / f"{program.name}.qcow2"
            request = "\0".join([key.decode(), "disk0", str(target)]).encode()
            if run(PROGRAMS[0], "export", request, folder)[0] != (b"", b""):
                raise ValueError("Rust could not read the compressed disk")
            tool("qemu-img", "compare", "-q", target, raw)
            if program == PROGRAMS[1]:
                # Interrupted after publishing the compressed overlay but before saving its metadata.
                committed = saved.read_bytes()
                saved.write_text(json.dumps(config))
                copy = folder / "copy.brimg"
                shutil.copyfile(folder / packed["compressed"], copy)
                if run(program, "recover-conversion", key, folder)[0] != (b"", b"") or json.loads(saved.read_bytes()) != config:
                    raise ValueError("Ambiguous compressed bases must not be adopted")
                copy.unlink()
                if run(program, "recover-conversion", key, folder)[0] != (b"", b"") or saved.read_bytes() != committed:
                    raise ValueError("Could not recover interrupted compression")
                # Write a whole cluster into the overlay. Decompression must merge it.
                address = json.loads(subprocess.check_output(
                    ["qemu-img", "info", "--output=json", source], cwd=folder, timeout=10))["backing-filename"]
                tool("qemu-img", "rebase", "-u", "-b", "", source)
                tool("qemu-io", "-f", "qcow2", "-c", "write -P 99 131072 131072", source)
                tool("qemu-img", "rebase", "-u", "-F", "raw", "-b", address, source)
                with raw.open("r+b") as stream:
                    stream.seek(131072)
                    stream.write(bytes([99]) * 131072)
            convert("decompress")
            if program == PROGRAMS[1]:
                decompressed = saved.read_bytes()
                saved.write_bytes(committed)
                if run(program, "recover-conversion", key, folder)[0] != (b"", b"") or saved.read_bytes() != decompressed:
                    raise ValueError("Could not recover interrupted decompression")
            if (folder / packed["compressed"]).exists() or duplicate.read_bytes() != b"keep":
                raise ValueError("Conversion left a private base or modified an unrelated file")
            if json.loads(saved.read_bytes())["disks"][0].get("compressed") is not None:
                raise ValueError("The machine still refers to a compressed base")
            tool("qemu-img", "compare", "-q", source, raw)


def compare_packed_exports(profile):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        block = 131072
        identity = bytes(range(16))
        compressed = bytes.fromhex("53ffff01003e80d3c48331a87a1f00482c6a1e593d7b0f")
        raw = bytes([79]) * block
        index = (struct.pack("<QQII", 0, 8192, len(compressed), zlib.crc32(compressed)) +
                 struct.pack("<QQII", 2, 8192 + len(compressed), block, zlib.crc32(raw)))
        header = struct.pack("<8sII16sQQQQI8x", b"EPBRDISK", 1, block, identity, 1, block * 4,
                             8192 + len(compressed) + block, len(index), zlib.crc32(index))
        image = header + struct.pack("<I", zlib.crc32(header)) + bytes(8192 - 80) + compressed + raw + index
        expected = bytearray(bytes(range(16)) * 8192 + bytes(block) + raw + bytes(2 * block))
        expected[block:block + 1024] = bytes([37]) * 1024
        noise = random.Random(41).randbytes(block)
        expected[4 * block:] = noise + bytes([103]) * 512
        (root / "expected.raw").write_bytes(expected)
        disk = dict(id="disk0", file="VM disk.qcow2", bus="virtio", compressed="base.brimg")
        config = dict(profile, name="Packed VM", disks=[disk])
        backing = f"nbd+unix:///{identity.hex()}?socket=emupilot.sock"

        for program in PROGRAMS:
            vm = root / program.name
            vm.mkdir()
            base = vm / disk["compressed"]
            base.write_bytes(image)
            (vm / "saved.ftvm").write_text(json.dumps(config))

            def tool(*args):
                subprocess.run(args, cwd=vm, check=True, capture_output=True, timeout=30)

            def export(which, target, reject=False):
                request = "\0".join([uuid.UUID(config["id"]).hex, which, str(target)]).encode()
                (out, err), _ = run(program, "export", request, vm)
                if err or bool(out) != reject:
                    raise ValueError(f"Packed export mismatch for {program.name} {out!r} {err!r}")

            tool("qemu-img", "create", "-q", "-f", "qcow2", disk["file"], str(len(expected)))
            tool("qemu-io", "-f", "qcow2", "-c", "write -P 37 131072 1024", disk["file"])
            (vm / "noise").write_bytes(noise)
            tool("qemu-io", "-f", "qcow2", "-c", f"write -s noise {4 * block} {block}",
                 "-c", f"write -P 103 {5 * block} 512", disk["file"])
            tool("qemu-img", "rebase", "-u", "-f", "qcow2", "-F", "raw", "-b", backing, disk["file"])
            if program == PROGRAMS[1]:
                (vm / "emupilot.sock").write_bytes(b"keep")
            overlay = (vm / disk["file"]).read_bytes()
            export("disk0", vm / "standalone.qcow2")
            export("", vm)
            for path in ["standalone.qcow2", "Packed VM/Packed VM-disk1.vmdk"]:
                tool("qemu-img", "compare", "-q", path, str(root / "expected.raw"))
            descriptor = (vm / "Packed VM/Packed VM.ovf").read_text()
            if f'ovf:capacity="{len(expected)}"' not in descriptor:
                raise ValueError(f"Wrong resized overlay capacity for {program.name}")
            request = "\0".join([uuid.UUID(config["id"]).hex, "Independent", "full"]).encode()
            result, _ = run(program, "clone", request, vm)
            if result != (b"ok", b""):
                raise ValueError(f"Packed clone failed for {program.name}: {result}")
            clone = vm / "Independent"
            saved = clone / "Independent.ftvm"
            copied = json.loads(saved.read_bytes())
            drive = copied["disks"][0]
            if drive["compressed"] != "Independent.brimg" or drive["file"] != "Independent.qcow2":
                raise ValueError(f"Unexpected compressed clone names: {drive}")
            packed = (clone / drive["compressed"]).read_bytes()
            if packed[16:32] == identity or not block < len(packed) < 2 * block:
                raise ValueError("Clone did not recompress with an independent identity")
            saved.rename(clone / "saved.ftvm")
            base.rename(vm / "hidden.brimg")
            try:
                target = clone / "verify.qcow2"
                request = "\0".join([uuid.UUID(copied["id"]).hex, "disk0", str(target)]).encode()
                result, _ = run(PROGRAMS[0], "export", request, clone)
                if result != (b"", b""):
                    raise ValueError(f"Rust could not read the clone: {result}")
                tool("qemu-img", "compare", "-q", target, str(root / "expected.raw"))
            finally:
                (vm / "hidden.brimg").rename(base)
            if base.read_bytes() != image or (vm / disk["file"]).read_bytes() != overlay:
                raise ValueError("Packed export changed a source disk")
            # A commit folds the active layer into the frozen overlay. A fork must
            # stream into both children and preserve the portable NBD backing URI.
            saved = vm / "saved.ftvm"
            key = uuid.UUID(config["id"]).hex

            def edit(action, ident="", name=""):
                result, _ = run(program, "snapshot", "\0".join([key, action, ident, name]).encode(), vm)
                if result != (b"", b""):
                    raise ValueError(f"Packed snapshot {action} failed for {program.name}: {result}")
                return json.loads(saved.read_bytes()).get("snapshots", {}).get("current")

            def write_layer(pattern):
                # Write a whole cluster to a disposable child without a running NBD server.
                child = json.loads(saved.read_bytes())["disks"][0]["file"]
                parent = json.loads(subprocess.check_output(
                    ["qemu-img", "info", "--output=json", child], cwd=vm, timeout=10))["backing-filename"]
                tool("qemu-img", "rebase", "-u", "-b", "", child)
                tool("qemu-io", "-f", "qcow2", "-c", f"write -P {pattern} {3 * block} {block}", child)
                tool("qemu-img", "rebase", "-u", "-F", "qcow2", "-b", parent, child)

            def verify_layer(pattern):
                target = vm / f"merged-{pattern}.qcow2"
                export("disk0", target)
                expected[3 * block:4 * block] = bytes([pattern]) * block
                (vm / "merged.raw").write_bytes(expected)
                tool("qemu-img", "compare", "-q", target, "merged.raw")
                target.unlink()
                if base.read_bytes() != image:
                    raise ValueError("Snapshot deletion modified the compressed base")

            first = edit("take", name="First")
            write_layer(44)
            edit("delete", first)
            verify_layer(44)
            fork = edit("take", name="Fork")
            write_layer(55)
            second = edit("take", name="Second")
            edit("restore", fork)
            if program == PROGRAMS[1]:
                # Interrupt the second stream, then retry with one child already rebased.
                shim = vm / "qemu-img"
                trace = vm / "merge-dirs"
                shim.write_text(f"""#!{sys.executable}
import os, sys
from pathlib import Path
trace = Path({str(trace)!r})
if sys.argv[1] == "rebase" and "-u" not in sys.argv:
    with trace.open("a") as log:
        print(os.getcwd(), file=log)
    if len(trace.read_text().splitlines()) == 2:
        sys.exit(1)
real = {shutil.which("qemu-img")!r}
os.execv(real, [real, *sys.argv[1:]])
""")
                shim.chmod(0o700)
                failed = subprocess.run([program, "snapshot"], cwd=vm, capture_output=True, check=True,
                                        input="\0".join([key, "delete", fork, ""]).encode(), timeout=30,
                                        env=dict(os.environ, PATH=str(vm) + os.pathsep + os.environ["PATH"]))
                dirs = trace.read_text().splitlines()
                if (failed.stderr or not failed.stdout.startswith(b"The snapshot could not be merged.")
                        or len(dirs) != 2 or any(Path(name).exists() for name in dirs)):
                    raise ValueError("Interrupted packed merge did not release its private helpers")
                shim.unlink()
            edit("delete", fork)
            verify_layer(44)
            edit("restore", second)
            verify_layer(55)
            # Repeat one level deeper, rebasing onto a local QCOW2 ancestor.
            nested = edit("take", name="Nested")
            write_layer(66)
            leaf = edit("take", name="Leaf")
            edit("restore", nested)
            edit("delete", nested)
            verify_layer(55)
            edit("restore", leaf)
            verify_layer(66)
            if program == PROGRAMS[1] and os.name == "posix" and shutil.which("qemu-system-x86_64"):
                # Start a fresh packed tree with QEMU's explicit NBD backing node.
                (vm / disk["file"]).write_bytes(overlay)
                saved.write_text(json.dumps(dict(config, drives=[], nics=[], memory_mib=256,
                                                  sound=False, firmware="bios")))

                def live_delete(ident, power):
                    request = "\0".join([key, ident, power]).encode()
                    result, _ = run(program, "live-delete", request, vm)
                    if result != (f"{power}|{power}".encode(), b""):
                        raise ValueError(f"Packed live merge changed guest power or failed {result}")

                first = edit("take", name="Running")
                write_layer(77)
                live_delete(first, "running")
                verify_layer(77)
                fork = edit("take", name="Paused")
                write_layer(88)
                child = edit("take", name="Leaf")
                edit("restore", fork)
                live_delete(fork, "paused")
                verify_layer(77)
                edit("restore", child)
                verify_layer(88)
            if program == PROGRAMS[1]:
                if (vm / "emupilot.sock").read_bytes() != b"keep":
                    raise ValueError("Packed export touched a pre-existing socket path")
                for invalid in [image[:8192] + b"!" + image[8193:], image[:-1]]:
                    base.write_bytes(invalid)
                    export("disk0", vm / "invalid.qcow2", reject=True)
                    if (vm / "invalid.qcow2").exists():
                        raise ValueError("Packed export published a damaged image")


def compare_exports():
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        run(PROGRAMS[0], "create", b"", root)
        profiles = [json.loads(p.read_bytes()) for p in root.glob("*.ftvm")]
        if not profiles:
            raise ValueError("No OVF reference profiles")
        for profile in profiles:
            compare("ovf", json.dumps(profile).encode(), cwd=root)
        vm = root / "VM"
        vm.mkdir()
        config = next(p for p in profiles if p["guest"] == "alpine-x64")
        compare_disk_conversion(config)
        compare_conversion_formats(config)
        compare_configured_raw(config)
        compare_conversion_conflicts(config)
        compare_disk_compaction(config)
        if os.name == "posix" and shutil.which("qemu-system-x86_64"):
            compare_compaction_admission(next(p for p in profiles if p["guest"] == "windows-xp"))
        compare_store_changes(config)
        compare_packed_exports(config)
        disks = [dict(id=f"disk{i}", file=name, bus="virtio", independent=i == 1)
                 for i, name in enumerate(["active, café.qcow2", "independent.raw"])]
        config.update(name="Apps & données", disks=disks, cpu=dict(sockets=2, cores=3))
        saved = vm / "saved.ftvm"
        original = json.dumps(config).encode()
        saved.write_bytes(original)
        key = uuid.UUID(config["id"]).hex

        def qemu(*args):
            return subprocess.check_output(args, cwd=vm, timeout=30)

        def export(program, disk, path, expected=key, reject=False):
            request = "\0".join([expected, disk, str(path)]).encode()
            (out, err), _ = run(program, "export", request, vm)
            if err or bool(out) != reject:
                raise ValueError(f"{program.name} export of {disk!r} returned {out!r} {err!r}")

        qemu("qemu-img", "create", "-q", "-f", "qcow2", "base.qcow2", "4M")
        qemu("qemu-io", "-f", "qcow2", "-c", "write -P 61 0 4096", "base.qcow2")
        qemu("qemu-img", "create", "-q", "-f", "qcow2", "-F", "qcow2", "-b", "base.qcow2", disks[0]["file"])
        qemu("qemu-io", "-f", "qcow2", "-c", "write -P 107 65536 4096", disks[0]["file"])
        (vm / disks[1]["file"]).write_bytes(b"independent data" * 65536)
        sources = {p: p.read_bytes() for p in vm.iterdir()}
        documents = []
        for program in PROGRAMS:
            dest = root / program.name
            dest.mkdir()
            export(program, "", dest)
            folder = dest / config["name"]
            descriptor = folder / (config["name"] + ".ovf")
            documents.append(descriptor.read_bytes())
            for i, disk in enumerate(disks):
                flat = dest / f"export {i}.qcow2"
                export(program, disk["id"], flat)
                vmdk = folder / f"{config['name']}-disk{i+1}.vmdk"
                for output, fmt in [(flat, "qcow2"), (vmdk, "vmdk")]:
                    info = json.loads(qemu("qemu-img", "info", "--output=json", output))
                    if info["format"] != fmt or "backing-filename" in info:
                        raise ValueError(f"Export is not standalone {output}")
                    qemu("qemu-img", "compare", "-q", "-f", "raw" if i else "qcow2", "-F", fmt, disk["file"], output)
            if any(path.read_bytes() != data for path, data in sources.items()):
                raise ValueError("Export modified the source")
        if documents[0] != documents[1]:
            raise ValueError("Multi-disk OVF descriptors differ")
        for fmt in ["vmdk", "vdi", "vhdx"]:
            source = "converted." + fmt
            qemu("qemu-img", "convert", "-f", "qcow2", "-O", fmt, disks[0]["file"], source)
            saved.write_text(json.dumps(dict(config, disks=[dict(disks[0], file=source)])))
            for program in PROGRAMS:
                flat = root / program.name / f"from-{fmt}.qcow2"
                export(program, "disk0", flat)
                qemu("qemu-img", "compare", "-q", "-f", "qcow2", "-F", "qcow2", disks[0]["file"], flat)
        saved.write_bytes(original)
        blood = PROGRAMS[1]
        before = {p: p.read_bytes() for p in dest.rglob("*") if p.is_file()}
        export(blood, "", dest, reject=True)
        export(blood, "disk0", dest / "export 0.qcow2", reject=True)
        export(blood, "disk0", dest / "wrong.qcow2", "0" * 32, True)
        export(blood, "unknown", dest / "missing.qcow2", reject=True)
        saved.write_text(json.dumps(dict(config, disks=[dict(disks[0], compressed="base.brimg")])))
        export(blood, "disk0", dest / "packed.qcow2", reject=True)
        saved.write_text(json.dumps(dict(config, saved_state={})))
        export(blood, "disk0", dest / "suspended.qcow2", reject=True)
        saved.write_bytes(original)
        if before != {p: p.read_bytes() for p in dest.rglob("*") if p.is_file()}:
            raise ValueError("Rejected export changed files")
        (vm / disks[1]["file"]).unlink()
        failed = root / "partial"
        failed.mkdir()
        export(blood, "", failed, reject=True)
        if list(failed.iterdir()):
            raise ValueError("Partial appliance left after second disk failed")
        (vm / "base.qcow2").rename(root / "outside.qcow2")
        (vm / "base.qcow2").symlink_to(root / "outside.qcow2")
        export(blood, "disk0", failed / "symlink.qcow2", reject=True)
        if list(failed.iterdir()):
            raise ValueError("Followed a symlink outside the machine")


def compare_snapshots():
    traces = []
    for program in PROGRAMS:
        with tempfile.TemporaryDirectory() as tmp:
            traces.append(snapshot_trace(program, Path(tmp)))
    if len(traces[0]) != len(traces[1]):
        raise ValueError("Snapshot trace lengths differ")
    for index, (rust, blood) in enumerate(zip(*traces), 1):
        if rust != blood:
            fields = sorted(k for k in rust[1].keys() | blood[1].keys() if rust[1].get(k) != blood[1].get(k))
            raise ValueError(f"Snapshot mismatch at step {index} ({rust[0]}), differing fields {fields}, "
                             f"files {rust[2:]} vs {blood[2:]}")


def check_auto_protect():
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        run(PROGRAMS[0], "create", b"", root)
        config = next(c for c in (json.loads(p.read_bytes()) for p in root.glob("*.ftvm")) if c["guest"] == "windows-xp")
        folder = root / "scheduled"
        folder.mkdir()
        saved = folder / "saved.ftvm"
        key = uuid.UUID(config["id"]).hex
        config.update(nics=[], drives=[], memory_mib=128, sound=False,
                      disks=[dict(id="disk0", file="Boot.qcow2", bus="ide")])
        config.setdefault("options", {})["auto_protect"] = dict(enabled=True, interval_minutes=30, keep=1)
        saved.write_text(json.dumps(config))
        raw = folder / "boot.raw"
        raw.write_bytes(b"\xfa\xf4\xeb\xfd".ljust(510, b"\0") + b"\x55\xaa")
        with raw.open("ab") as stream:
            stream.truncate(16 << 20)
        subprocess.run(["qemu-img", "convert", "-O", "qcow2", "boot.raw", "Boot.qcow2"],
                       cwd=folder, check=True, timeout=30, capture_output=True)
        manual, _ = run(PROGRAMS[1], "snapshot", "\0".join([key, "take", "", "Manual"]).encode(), folder)
        if manual != (b"", b""):
            raise ValueError(f"Manual snapshot setup failed {manual}")

        def tick(state):
            result, _ = run(PROGRAMS[1], "auto-protect", "\0".join([key, "", state]).encode(), folder)
            if result != (f"{state}|{state}".encode(), b""):
                raise ValueError(f"Scheduled snapshot changed power or failed {result}")
            return json.loads(saved.read_bytes())["snapshots"]["items"]

        if len(tick("paused")) != 1:
            raise ValueError("Scheduled snapshot taken while paused")
        items = tick("running")
        if len(items) != 2 or not items[-1]["auto"] or not items[-1]["name"].startswith("Scheduled "):
            raise ValueError("Missing automatic capture")
        if tick("running") != items:
            raise ValueError("Ignored automatic snapshot interval")
        config = json.loads(saved.read_bytes())
        config["snapshots"]["items"][-1]["created"] = "2020-01-01T00:00:00Z"
        saved.write_text(json.dumps(config))
        # Fail the automatic overlay creation before the disk switch.
        shim = folder / "qemu-img"
        shim.write_text(f"""#!{sys.executable}
import os, sys
if sys.argv[1] == "create":
    sys.exit(1)
real = {shutil.which("qemu-img")!r}
os.execv(real, [real, *sys.argv[1:]])
""")
        shim.chmod(0o700)
        original = saved.read_bytes()
        failed = subprocess.run([PROGRAMS[1], "auto-protect"], cwd=folder, capture_output=True, check=True,
                                input="\0".join([key, "", "running"]).encode(), timeout=60,
                                env=dict(os.environ, PATH=str(folder) + os.pathsep + os.environ["PATH"]))
        shim.unlink()
        if (failed.stderr or failed.stdout != b"Could not create the snapshot disk overlays."
                or saved.read_bytes() != original):
            raise ValueError(f"Failed automatic capture modified the snapshot tree or power state {failed}")
        latest = tick("running")
        if (len(latest) != 2 or latest[0]["id"] != items[0]["id"] or not latest[1]["auto"]
                or latest[1]["id"] == items[1]["id"]):
            raise ValueError("Scheduled snapshot retention did not preserve the manual snapshot")


def check_live_delete():
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        run(PROGRAMS[0], "create", b"", root)
        config = next(c for c in (json.loads(p.read_bytes()) for p in root.glob("*.ftvm")) if c["guest"] == "windows-xp")
        folder = root / "live-delete"
        folder.mkdir()
        saved = folder / "saved.ftvm"
        disks = [dict(id=f"disk{i}", file=file, bus="ide") for i, file in enumerate(["Boot.qcow2", "Data.qcow2"])]
        config.update(nics=[], drives=[], memory_mib=128, sound=False, disks=disks)
        saved.write_text(json.dumps(config), encoding="utf-8")
        key = uuid.UUID(config["id"]).hex
        ids = {None: None}

        def qemu(*args):
            return subprocess.check_output(args, cwd=folder, timeout=30)

        # CLI, HLT, jump back to HLT. The guest never modifies either disk.
        raw = folder / "boot.raw"
        raw.write_bytes(b"\xfa\xf4\xeb\xfd".ljust(510, b"\0") + b"\x55\xaa")
        with raw.open("ab") as stream:
            stream.truncate(16 << 20)
        qemu("qemu-img", "convert", "-f", "raw", "-O", "qcow2", raw, disks[0]["file"])
        qemu("qemu-img", "create", "-q", "-f", "qcow2", disks[1]["file"], "16M")

        def active():
            return {d["id"]: d["file"] for d in json.loads(saved.read_bytes())["disks"]}

        def write(layer):
            for i, disk in enumerate(disks):
                command = f"write -P {layer * 10 + i} {layer << 16} 4096"
                qemu("qemu-io", "-f", "qcow2", "-c", command, active()[disk["id"]])

        def offline(action, label, interrupted=False):
            target, name = ("", label) if action == "take" else (ids[label], "")
            request = "\0".join([key, action, target, name]).encode()
            (out, err), _ = run(PROGRAMS[1], "snapshot", request, folder)
            if err or bool(out) != interrupted:
                raise ValueError(f"Unexpected {action} {label} result: {out!r} {err!r}")
            if action == "take":
                item = json.loads(saved.read_bytes())["snapshots"]["items"][-1]
                ids[label] = item["id"]
                return item["disks"]

        relay = snapshot_relay(folder)
        writes = {"disk0": [], "disk1": []}

        def with_writes(request, fault, generation):
            result = subprocess.run([PROGRAMS[1], "live-delete"], input=request, capture_output=True, cwd=folder,
                                    env=dict(os.environ, PATH=str(relay) + os.pathsep + os.environ["PATH"],
                                             SNAP_FAULT=fault, GENERATION=str(generation)), timeout=45, check=True)
            # Both disks receive writes on the live backend before commit, during copy,
            # and at ready. Only a resumed guest gets a write after the switch.
            for i in range(2):
                count = 3 if i == 1 and fault != "writes" else 4
                writes[f"disk{i}"].extend(range(generation, generation + count))
            return result.stdout, result.stderr

        def delete(label, status, current, parents, files):
            request = "\0".join([key, ids[label], status]).encode()
            if label == "right":
                result = with_writes(request, "writes", 20)
            else:
                result, _ = run(PROGRAMS[1], "live-delete", request, folder)
            if result != (f"{status}|{status}".encode(), b""):
                raise ValueError(f"Live delete {label} in {status}: {result}")
            tree = json.loads(saved.read_bytes())["snapshots"]
            expected = {ids[name]: (ids[parent], files[name]) for name, parent in parents.items()}
            actual = {s["id"]: (s["parent"], s["disks"]) for s in tree["items"]}
            if tree["current"] != ids[current] or actual != expected or active() != files["active"]:
                raise ValueError(f"Incorrect snapshot tree or disk mapping after deleting {label}")
            if {p.name for p in folder.glob("*.qcow2")} != {f for pair in files.values() for f in pair.values()}:
                raise ValueError(f"Missing or obsolete images after deleting {label}")
            # Reopen every layer after QEMU exits, including the inactive branch.
            for name, parent in {**parents, "active": current}.items():
                for disk, image in files[name].items():
                    qemu("qemu-img", "check", "-q", image)
                    info = json.loads(qemu("qemu-img", "info", "--output=json", image))
                    backing = files[parent][disk] if parent else None
                    if info.get("backing-filename") != backing:
                        raise ValueError(f"Wrong backing file for {image} after deleting {label}: {info}")

        def verify(pair, layers):
            for i, disk in enumerate(disks):
                expected = bytearray(raw.read_bytes() if i == 0 else bytes(16 << 20))
                for layer in layers:
                    offset = layer << 16
                    expected[offset:offset + 4096] = bytes([layer * 10 + i]) * 4096
                if 6 in layers:
                    for value in writes[disk["id"]]:
                        offset = value << 16
                        expected[offset:offset + 4096] = bytes([value]) * 4096
                image = pair[disk["id"]]
                qemu("qemu-img", "convert", "-O", "raw", image, "verify.raw")
                if (folder / "verify.raw").read_bytes() != expected:
                    raise ValueError(f"Wrong contents for {image}, expected layers {layers}")

        write(1)
        base = offline("take", "base")
        write(2)
        # Force a late failure after both overlays exist, before registration.
        original = saved.read_bytes()
        broken = json.loads(original)
        broken["snapshots"]["items"][0]["config"]["options"]["board"]["acpi_tables"] = ["Broken.qcow2"]
        (folder / "Broken.qcow2").write_bytes(b"board file")
        saved.write_text(json.dumps(broken))
        prior = saved.read_bytes()
        request = "\0".join([key, ids["base"], "running", "Broken", "linked"]).encode()
        result, _ = run(PROGRAMS[1], "live-clone", request, folder)
        if (result != (b"Cloning failed. Check the source files, disk space and permissions.", b"")
                or saved.read_bytes() != prior or (folder / "Broken").exists()):
            raise ValueError("Failed live clone leaked a registration or partial output")
        (folder / "Broken.qcow2").unlink()
        saved.write_bytes(original)
        for status, kind in [("paused", "full"), ("running", "linked")]:
            label = "Copy-" + status
            request = "\0".join([key, ids["base"], status, label, kind]).encode()
            result, _ = run(PROGRAMS[1], "live-clone", request, folder)
            if result != (f"{status}|{status}".encode(), b""):
                raise ValueError(f"Snapshot clone changed power or failed in {status} {result}")
            entry = json.loads(saved.read_bytes())["snapshots"]["items"][0]
            target = folder / label
            path = target / f"{label}.ftvm"
            registered = [str(path.resolve())] if kind == "linked" else []
            if entry["name"] != "Renamed" or entry.get("clones", []) != registered:
                raise ValueError("A subsequent snapshot edit lost the clone registration")
            copy = json.loads(path.read_bytes())
            if {d["id"] for d in copy["disks"]} != set(base):
                raise ValueError("Missing cloned disk")
            for disk in copy["disks"]:
                new = target / disk["file"]
                original = folder / base[disk["id"]]
                qemu("qemu-img", "compare", "-q", original, new)
                info = json.loads(qemu("qemu-img", "info", "--output=json", new))
                if info.get("backing-filename") != (str(original.resolve()) if kind == "linked" else None):
                    raise ValueError("Live clone backing file differs")
            if kind == "linked":
                before = saved.read_bytes()
                request = "\0".join([key, "delete", ids["base"], ""]).encode()
                result, _ = run(PROGRAMS[1], "snapshot", request, folder)
                expected = f"'Renamed' cannot be deleted because the linked clone '{label}' depends on it."
                if result != (expected.encode(), b"") or saved.read_bytes() != before:
                    raise ValueError("Linked clone did not protect its snapshot")
            shutil.rmtree(target)
        middle = offline("take", "middle")
        write(3)
        offline("take", "fork")
        write(4)
        # Commit the frozen child and repoint its running grandchild.
        delete("middle", "running", "fork", {"base": None, "fork": "base"},
               {"base": base, "fork": middle, "active": active()})
        verify(active(), [1, 2, 3, 4])
        left = offline("take", "left")
        offline("restore", "fork")
        write(5)
        right = offline("take", "right")
        write(6)
        # Stream the live branch and rebase its offline sibling onto base.
        delete("fork", "paused", "right", {"base": None, "left": "base", "right": "base"},
               {"base": base, "left": left, "right": right, "active": active()})
        verify(base, [1])
        verify(left, [1, 2, 3, 4])
        verify(right, [1, 2, 3, 5])
        verify(active(), [1, 2, 3, 5, 6])
        delete("right", "running", "base", {"base": None, "left": "base"},
               {"base": base, "left": left, "active": right})
        verify(right, [1, 2, 3, 5, 6])

        # Leave only disk1 in the journal, then restart and finish the active commit live.
        offline("take", "retry")
        write(7)
        data = folder / active()["disk1"]
        hidden = data.rename(folder / "missing")
        try:
            offline("delete", "retry", interrupted=True)
        finally:
            hidden.rename(data)
        partial = json.loads(saved.read_bytes())["snapshots"]["items"][-1]
        if not partial["deleting"] or partial["disks"] != {"disk1": right["disk1"]}:
            raise ValueError("Expected a pending disk1 deletion")
        delete("retry", "paused", "base", {"base": None, "left": "base"},
               {"base": base, "left": left, "active": right})
        verify(right, [1, 2, 3, 5, 6, 7])
        for layer, fault in enumerate(["pivot-reply", "pivot-save"], start=8):
            offline("take", fault)
            write(layer)
            request = "\0".join([key, ids[fault], "running"]).encode()
            out, err = with_writes(request, fault, layer * 4)
            if (not (folder / "triggered").exists() or (folder / "resumed").exists()
                    or err or not out.startswith(b"Merge unconfirmed.")):
                raise ValueError(f"Unexpected {fault} result {out!r} {err!r}")
            (folder / "triggered").unlink()
            remaining = json.loads(saved.read_bytes())["snapshots"]["items"][-1]
            if not remaining["deleting"] or remaining["disks"] != {"disk1": right["disk1"]}:
                raise ValueError(f"Lost per-disk journal during {fault}")
            layers = [1, 2, 3, 5, 6, *range(7, layer + 1)]
            verify(active(), layers)
            delete(fault, "running", "base", {"base": None, "left": "base"},
                   {"base": base, "left": left, "active": right})
            verify(active(), layers)
        offline("restore", "left")
        verify(active(), [1, 2, 3, 4])


def check_memory():
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        run(PROGRAMS[0], "create", b"", root)
        config = next(c for c in (json.loads(p.read_bytes()) for p in root.glob("*.ftvm")) if c["guest"] == "windows-xp")
        folder = root / "snapshot"
        folder.mkdir()
        config.update(nics=[], memory_mib=128, sound=False, disks=[dict(id="disk0", file="Boot.qcow2", bus="ide")])
        saved = folder / "saved.ftvm"
        saved.write_text(json.dumps(config), encoding="utf-8")
        key = uuid.UUID(config["id"]).hex.encode()
        # A tiny offline BIOS boot sector marks physical address 0x5000 and halts.
        sector = bytes.fromhex("fa 31 c0 8e d8 c7 06 00 50 42 4c f4 eb fd")
        raw = folder / "boot.raw"
        raw.write_bytes(sector.ljust(510, b"\0") + b"\x55\xaa")
        with raw.open("ab") as stream:
            stream.truncate(16 << 20)
        subprocess.run(["qemu-img", "convert", "-f", "raw", "-O", "qcow2", raw, folder / "Boot.qcow2"],
                       timeout=30, check=True)
        def cycle(mode):
            result, _ = run(PROGRAMS[1], mode, key, folder)
            expected = b"postmigrate|running" if mode == "capture-memory" else b"paused|running"
            if result != (expected, b""):
                raise ValueError(f"{mode} unexpected QEMU state: {result}")
            return (folder / "page.bin").read_bytes()
        refused, _ = run(PROGRAMS[1], "hibernate-refused", key, folder)
        if refused != (b"running|Windows refused to hibernate.", b""):
            raise ValueError(f"Hibernation refusal changed the machine: {refused}")
        private = folder / "saved.vmss"
        for mode in ("suspend", "suspend-paused"):
            result, _ = run(PROGRAMS[1], mode, key, folder)
            suspended = json.loads(saved.read_bytes())
            if PROGRAMS[0] != PROGRAMS[1]:
                (loaded, errors), _ = run(PROGRAMS[0], "snapshot-config", b"", folder)
                if errors or json.loads(loaded).get("saved_state", {}).get("file") != private.name:
                    raise ValueError("Rust could not load the suspended machine")
            if result != (b"suspended", b"") or suspended.pop("saved_state", None) != dict(file=private.name, shared=False, accelerator="tcg"):
                raise ValueError(f"Unexpected {mode} result {result}")
            page = (folder / "page.bin").read_bytes()
            (folder / "page.bin").unlink()
            if not private.is_file() or page[:2] != b"BL" or cycle("resume-memory") != page:
                raise ValueError(f"Guest RAM changed across {mode}")
            resumed = json.loads(saved.read_bytes())
            if private.exists() or resumed.pop("saved_state", None) or suspended != resumed:
                raise ValueError(f"Unexpected changes after {mode}")
        private.write_bytes(b"existing")
        result, _ = run(PROGRAMS[1], "suspend", key, folder)
        if not result[0].startswith(b"running|Could not create") or result[1] or private.read_bytes() != b"existing":
            raise ValueError(f"Suspend collision mishandled {result}")
        private.unlink()
        page = cycle("capture-memory")
        if len(page) != 4096 or page[:2] != b"BL":
            raise ValueError(f"Boot memory marker missing: {page[:10]!r}")
        state = json.loads(saved.read_bytes())
        if [s["name"] for s in state["snapshots"]["items"]] != ["Paused", "Running"]:
            raise ValueError("Expected two live snapshots")
        point = state["snapshots"]["items"][0]
        if point.get("accelerator") != "tcg":
            raise ValueError("Snapshot lost the software CPU marker")
        original = saved.read_bytes()
        point["accelerator"] = "unknown"
        saved.write_text(json.dumps(state), encoding="utf-8")
        unchanged = saved.read_bytes()
        layers = set(folder.glob("*.qcow2"))
        request = b"\0".join([key, b"restore", point["id"].encode(), b""])
        preflight, _ = run(PROGRAMS[1], "snapshot", request.replace(b"restore", b"check-restore"), folder)
        result, _ = run(PROGRAMS[1], "snapshot", request, folder)
        if (preflight != result or not result[0].startswith(b"Hardware acceleration unavailable") or result[1]
                or saved.read_bytes() != unchanged or set(folder.glob("*.qcow2")) != layers):
            raise ValueError(f"Incompatible snapshot did not preserve the current machine: {result}")
        saved.write_bytes(original)
        point["accelerator"] = "tcg"
        for item in state["snapshots"]["items"]:
            (folder / "page.bin").unlink()
            request = b"\0".join([key, b"restore", item["id"].encode(), b""])
            result, _ = run(PROGRAMS[1], "snapshot", request, folder)
            if result != (b"", b"") or cycle("resume-memory") != page:
                raise ValueError(f"Saved memory mismatch after restore: {result}")
            if json.loads(saved.read_bytes()).get("saved_state") or not (folder / item["memory"]).is_file():
                raise ValueError("Shared snapshot memory was discarded or remains pending")
        check_snapshot_faults(folder, key, json.loads(saved.read_bytes()), state["snapshots"]["items"][-1])
        for path in folder.glob("*.qcow2"):
            subprocess.run(["qemu-img", "check", "-q", path], check=True, timeout=30)


def snapshot_relay(folder):
    """Relay real QMP traffic and interrupt just one step of the disk or RAM handoff."""
    binary = shutil.which("qemu-system-x86_64")
    shim_dir = folder / "relay"
    shim_dir.mkdir()
    shim = shim_dir / "qemu-system-x86_64"
    shim.write_text(f"""#!{sys.executable}
import json, os, subprocess, sys
from pathlib import Path
p = subprocess.Popen([{binary!r}, *sys.argv[1:]], stdin=-1, stdout=-1)
def reply():
    while True:
        line = p.stdout.readline()
        if not line:
            raise SystemExit(p.wait())
        msg = json.loads(line)
        if "event" not in msg:
            return line, msg
        sys.stdout.buffer.write(line)
        sys.stdout.buffer.flush()
def send(line):
    sys.stdout.buffer.write(line)
    sys.stdout.buffer.flush()
send(reply()[0])
fault = os.environ["SNAP_FAULT"]
dismissed = 0
device = None
generation = int(os.environ.get("GENERATION", "0"))
def write_mark(stage):
    value = generation + stage
    command = 'qemu-io %s "write -q -P %d %d 4096"' % (device, value, value << 16)
    operation = dict(execute="human-monitor-command", arguments={{"command-line": command}})
    p.stdin.write(json.dumps(operation).encode() + b"\\n")
    p.stdin.flush()
    _, response = reply()
    if response.get("return") != "":
        raise RuntimeError(response)
for line in sys.stdin.buffer:
    request = json.loads(line)
    op = request["execute"]
    if (fault == "resume-save" or Path("triggered").exists()) and op == "cont":
        Path("resumed").touch()
    if op == "cont" and (fault == "startup" or (fault == "rollback" and Path("triggered").exists())):
        send(json.dumps(dict(id=request["id"], error=dict(desc="injected"))).encode() + b"\\n")
        Path("triggered").touch()
        continue
    if generation and op == "block-commit":
        device = request["arguments"]["device"]
        write_mark(0)
    p.stdin.write(line)
    p.stdin.flush()
    result, msg = reply()
    if generation and device and "return" in msg:
        if op == "block-commit":
            write_mark(1)
        if op == "query-jobs" and any(job["status"] == "ready" for job in msg["return"]):
            write_mark(2)
        if op == "cont":
            write_mark(3)
            device = None
    if (fault, op) in [("save", "migrate"), ("rollback", "migrate"), ("resume-save", "pmemsave")]:
        with open("saved.ftvm", "ab") as f:
            f.write(b" ")
        Path("triggered").touch()
    if op == "job-dismiss" and "return" in msg:
        dismissed += 1
    if fault == "pivot-save" and dismissed == 2 and op == "job-dismiss":
        with open("saved.ftvm", "ab") as f:
            f.write(b" ")
        Path("triggered").touch()
    if ((fault == "lost" and op == "transaction" and "return" in msg)
            or (fault == "pivot-reply" and op == "job-dismiss" and dismissed == 2)):
        Path("triggered").touch()
        send(b"invalid reply\\n")
    else:
        send(result)
    if op == "quit":
        break
p.wait(timeout=5)
""", encoding="utf-8")
    shim.chmod(0o700)
    return shim_dir


def check_snapshot_faults(folder, key, config, snapshot):
    shim_dir = snapshot_relay(folder)

    def inject(fault):
        trigger = folder / "triggered"
        mode = "resume-memory" if fault in ("startup", "resume-save") else "capture-memory"
        result = subprocess.run([PROGRAMS[1], mode], input=key, capture_output=True, cwd=folder,
                                env=dict(os.environ, PATH=str(shim_dir) + os.pathsep + os.environ["PATH"],
                                         SNAP_FAULT=fault), timeout=45)
        expected = {"resume-save": b"QEMU could not start the guest.",
                    "startup": b"QEMU could not start the guest.", "lost": b"Disk switch unconfirmed.",
                    "save": b"The machine file changed."}
        if not trigger.exists() or result.returncode or result.stderr or not result.stdout.startswith(expected[fault]):
            raise ValueError(f"Unexpected {fault} fault result {result}")
        trigger.unlink()

    saved = folder / "saved.ftvm"
    memory = folder / snapshot["memory"]
    private = folder / "saved.vmss"
    shutil.copyfile(memory, private)
    config["saved_state"] = dict(file=private.name, shared=False)
    saved.write_text(json.dumps(config), encoding="utf-8")
    before = saved.read_bytes()
    inject("startup")
    if saved.read_bytes() != before or private.read_bytes() != memory.read_bytes():
        raise ValueError("Failed startup consumed the saved memory")
    inject("resume-save")
    if ((folder / "resumed").exists() or saved.read_bytes() != before + b" "
            or private.read_bytes() != memory.read_bytes()):
        raise ValueError("Resume proceeded before the configuration was saved")
    private.unlink()
    config["saved_state"] = None
    saved.write_text(json.dumps(config), encoding="utf-8")
    before = saved.read_bytes()
    for mode, status in (("suspend", b"running"), ("suspend-paused", b"postmigrate")):
        result = subprocess.run([PROGRAMS[1], mode], input=key, capture_output=True, cwd=folder,
                                env=dict(os.environ, PATH=str(shim_dir) + os.pathsep + os.environ["PATH"],
                                         SNAP_FAULT="save"), timeout=45)
        if (result.returncode or result.stderr or not result.stdout.startswith(status + b"|The machine file changed.")
                or private.exists() or saved.read_bytes() != before + b" "
                or (folder / "resumed").exists() != (mode == "suspend")):
            raise ValueError(f"Failed {mode} did not preserve power and configuration {result}")
        (folder / "triggered").unlink()
        (folder / "resumed").unlink(missing_ok=True)
        saved.write_bytes(before)
    result = subprocess.run([PROGRAMS[1], "suspend"], input=key, capture_output=True, cwd=folder,
                            env=dict(os.environ, PATH=str(shim_dir) + os.pathsep + os.environ["PATH"],
                                     SNAP_FAULT="rollback"), timeout=45)
    if (result.returncode or result.stderr or private.exists() or saved.read_bytes() != before + b" "
            or result.stdout != b"postmigrate|Suspend failed and QEMU could not resume the virtual machine."):
        raise ValueError(f"Rejected suspend rollback lost guest state {result}")
    (folder / "triggered").unlink()
    (folder / "resumed").unlink()
    saved.write_bytes(before)
    files = set(folder.iterdir())
    inject("save")
    if saved.read_bytes() != before + b" " or set(folder.iterdir()) != files:
        raise ValueError("Failed save leaked layers or modified the machine")
    inject("lost")
    after = json.loads(saved.read_bytes())
    tree = after["snapshots"]
    last = tree["items"][-1]
    if (len(tree["items"]) != len(config["snapshots"]["items"]) + 1 or tree["current"] != last["id"]
            or last["disks"]["disk0"] != config["disks"][0]["file"]
            or not (folder / last["memory"]).is_file()):
        raise ValueError("Lost QMP acknowledgement lost snapshot data")
    top = after["disks"][0]["file"]
    info = subprocess.check_output(["qemu-img", "info", "--output=json", top], cwd=folder, timeout=30)
    if json.loads(info)["backing-filename"] != last["disks"]["disk0"]:
        raise ValueError("Lost QMP acknowledgement left a stale disk chain")


def check_acceleration(folder, config, key):
    """Trace the actual accelerator and CPU used for the disposable ARM64 guest."""
    binary = shutil.which("qemu-system-aarch64")
    shim = folder / "qemu-system-aarch64"
    shim.write_text('#!/bin/sh\nprintf "%s\\n" "$@" >> calls\nexec "$REAL_QEMU" "$@"\n')
    shim.chmod(0o700)
    env = {**os.environ, "PATH": str(folder) + os.pathsep + os.environ["PATH"], "REAL_QEMU": binary}
    modes = {"auto": "tcg", "emulated": "tcg"}
    if platform.system() == "Darwin" and platform.machine() == "arm64":
        support = subprocess.run(["/usr/sbin/sysctl", "-n", "kern.hv_support"], capture_output=True, timeout=5)
        listed = subprocess.check_output([binary, "-accel", "help"], timeout=5).splitlines()
        if support.stdout.strip() == b"1" and b"hvf" in listed:
            modes["auto"] = modes["hardware"] = "hvf"
    elif platform.system() == "Linux" and platform.machine() == "aarch64" and os.access("/dev/kvm", os.R_OK | os.W_OK):
        if b"kvm" in subprocess.check_output([binary, "-accel", "help"], timeout=5).splitlines():
            modes["auto"] = modes["hardware"] = "kvm"
    saved = folder / "saved.ftvm"
    # A traced executable is a separate installation. Verify that it cannot
    # silently borrow firmware from a different installation on PATH.
    refused = subprocess.run([PROGRAMS[1], "saved"], input=key, cwd=folder, env=env,
                             timeout=60, capture_output=True, check=True)
    if refused.stdout != b"refused" or refused.stderr or (folder / "calls").exists():
        raise ValueError("ARM64 launch did not stop at missing installation firmware")
    (folder / "share").symlink_to(Path(binary).parent.parent / "share/qemu", target_is_directory=True)
    for choice, accelerator in modes.items():
        (folder / "calls").unlink(missing_ok=True)
        saved.write_text(json.dumps(dict(config, accel=choice)))
        result = subprocess.run([PROGRAMS[1], "saved"], input=key, cwd=folder, env=env,
                                timeout=60, capture_output=True, check=False)
        if result.returncode or result.stderr or result.stdout != b"prelaunch\nrunning\npaused\nrunning\n":
            raise ValueError(f"Failed ARM64 guest lifecycle for {choice} ({accelerator}), exit {result.returncode}, "
                             f"stdout={result.stdout[:500]!r}, stderr={result.stderr[:500]!r}")
        lines = (folder / "calls").read_text().splitlines()
        args = lines[lines.index("-nodefaults"):]
        expected_cpu = "host" if accelerator != "tcg" else "max,pauth-impdef=on"
        if (args[args.index("-accel") + 1].split(",")[0] != accelerator
                or args[args.index("-cpu") + 1] != expected_cpu):
            raise ValueError(f"Wrong accelerator or CPU for {choice}")
    return ["arm64-" + mode for mode in modes]


def compare_live_reports(binary, machine, cwd):
    """Feed one paused QEMU's replies to both implementations."""
    commands = [
        {"execute": "qmp_capabilities"},
        {"execute": "query-pci"},
        {"execute": "human-monitor-command", "arguments": {"command-line": "info registers", "cpu-index": 0}},
        {"execute": "human-monitor-command", "arguments": {"command-line": "info mtree -f"}},
        {"execute": "quit"},
    ]
    proc = subprocess.run(
        [binary, "-machine", f"{machine},accel=tcg", "-S", "-smp", "2", "-nodefaults",
         "-display", "none", "-nic", "none", "-qmp", "stdio"],
        input="".join(json.dumps(command) + "\n" for command in commands).encode(),
        cwd=cwd, capture_output=True, check=True, timeout=30)
    replies = [obj["return"] for obj in map(json.loads, proc.stdout.splitlines()) if "return" in obj]
    if proc.stderr or len(replies) != len(commands) or not replies[1] or not replies[2] or "FlatView #" not in replies[3]:
        raise ValueError(f"Unexpected inspector replies or diagnostics from {binary}: {proc.stderr[:180]!r}")
    compare("inspect-pci", json.dumps(replies[1]).encode(), cwd=cwd)
    compare("inspect-processor", replies[2].encode(), cwd=cwd)
    compare("inspect-map", replies[3].encode(), cwd=cwd)


def compare_inspector():
    """Apply both inspectors to the same transport replies."""
    for dump in [b"", b"CS =0008 fffffff0 ffffffff\nSS =0010 00002000 ffffffff\nEIP=00000020 ESP=00000100",
                 b"PC=fffffffffffffff0 SP = 0000000012345678 PC=abcdef01 BAD=12345678912345678",
                 b"RIP=0123456789abcdef rsp=abcdef01"]:
        compare("inspect-processor", dump)
    compare("inspect-pci", b"[]")
    devices = [
        dict(bus=1, slot=i, function=2, class_info={"class": code}, qdev_id="",
             id=dict(vendor=0x1234, device=0xabcd), regions=[
                 dict(bar=0, address=0xfd000000, size=1 << 24), dict(bar=1, address=0),
                 dict(bar=2, address=-1), dict(bar=3, address=2**64 - 1),
                 dict(bar=4, address=0x100000000, size=4096)])
        for i, code in enumerate([0, 256, 512, 768, 1024, 1536, 1792, 2304, 3072, 0xff00])
    ]
    bridge = dict(class_info={"desc": "Bridge 雪"}, qdev_id="root", pci_bridge=dict(devices=devices))
    compare("inspect-pci", json.dumps([dict(devices=[bridge]), dict(devices=[{}])]).encode())
    ports = 'FlatView #0\n AS "I/O", root: io\n  0-7 (prio 0, i/o): dma\n'
    compare("inspect-map", ports.encode())
    compare("inspect-map", b'FlatView #0\n AS "memory", root: system\n  0-ffffffffffffffff (prio 0, ram): all\n')
    for pair in [b"full\nfull", b"full 0-3 5-8\nfull 1-4", b"full 0-3\nfull 4-7",
                 b"full 4-6 2-8 9-12\nfull 7-18 3-4", b"partial 0-1\nfull 0-9",
                 b"full 0-1\npartial 2-3", b"full\nfull 0-18446744073709551615",
                 b"full\nfull bad", b"unknown\nfull"]:
        compare("hw-footprint", pair)
    regions = ['FlatView #1', ' AS "memory", root: system',
               "  ffff0000-ffffffff (prio 0, container): pcie-mmcfg-mmio",
               "  1-2 (prio 0, container): unused", "  a-f (prio 0, container): ecam",
               "  1-ffffffffffffffff (prio 0, i/o): device @0"]
    for kind in ["ram", "ramd", "nv-ram", "rom", "nv-rom", "romd"]:
        regions.append(f"  0000000a-000fffff (prio 1, {kind}): {kind} @0001")
    compare("inspect-map", (ports + "\r\n".join(regions)).encode())
    for value in [None, False, 2**64 - 1, "name 雪", {"z": False, "a": [1, None, "quoted \"text\""]}]:
        compare("inspect-property", json.dumps(dict(name="test", type="any", value=value)).encode())


def check_packed_start(folder, config, key):
    if run(PROGRAMS[1], "packed", b"", folder)[0] != (b"", b""):
        raise ValueError("Compressed creation failed")
    vm = folder / "Custom VM"
    original = vm / "Custom VM.ftvm"
    disk = json.loads(original.read_bytes())["disks"][0]
    original.unlink()
    disk.update(id="disk0", bus="virtio")
    saved = vm / "saved.ftvm"
    saved.write_text(json.dumps(dict(config, disks=[disk])), encoding="utf-8")
    socket = vm / "emupilot.sock"
    socket.write_bytes(b"occupied")
    if config["guest"] == "windows-xp":
        check_failed_start(vm, key)
    for layer in range(3):
        if layer:
            request = key + b"\0take\0\0Layer " + str(layer).encode()
            if run(PROGRAMS[1], "snapshot", request, vm)[0] != (b"", b""):
                raise ValueError("Compressed snapshot failed")
        before = saved.read_bytes()
        compare("overlay-size", before, cwd=vm)
        result, _ = run(PROGRAMS[1], "saved", key, vm)
        if result != (b"prelaunch\nrunning\npaused\nrunning\n", b""):
            raise ValueError(f"Compressed boot failed at layer {layer}: {result}")
        if socket.read_bytes() != b"occupied" or saved.read_bytes() != before:
            raise ValueError("Compressed boot changed machine files")
    (vm / disk["compressed"]).write_bytes(b"broken")
    if run(PROGRAMS[1], "saved", key, vm)[0] != (b"refused", b""):
        raise ValueError("Accepted a broken compressed base")


def check_shared_reservation(folder, key):
    # No second disk writer. Blood asks the same lock and accounting code used at launch.
    if PROGRAMS[0] == PROGRAMS[1]:
        return
    with subprocess.Popen([PROGRAMS[0], "hold-guest"], cwd=folder, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as guest:
        try:
            ready, _, _ = select.select([guest.stdout], [], [], 45)
            if not ready or guest.stdout.readline().strip() != key:
                raise ValueError("Rust could not start the reservation fixture")
            result, _ = run(PROGRAMS[1], "reserve-guest", key, folder)
            if result != (b"The virtual machine is already running or starting.", b""):
                raise ValueError(f"Blood missed the active Rust reservation: {result}")
        finally:
            try:
                out, err = guest.communicate(input=b"x", timeout=30)
            except subprocess.TimeoutExpired:
                guest.kill()
                guest.communicate()
                raise
            if guest.returncode or out or err:
                raise ValueError(f"Rust reservation guest failed: {out!r} {err!r}")
    result, _ = run(PROGRAMS[1], "reserve-guest", key, folder)
    if result != (b"released", b""):
        raise ValueError(f"Guest reservation remained after shutdown: {result}")


def check_saved():
    accelerators = []
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        if run(PROGRAMS[0], "create", b"", tmp)[0] != (b"", b""):
            raise ValueError("Rust profile creation emitted diagnostics")
        profiles = {c["guest"]: c for c in (json.loads(p.read_bytes()) for p in root.glob("*.ftvm"))}
        for items in ([], [{}]):
            compare("overlay-notice", json.dumps({"snapshots": {"items": items}}).encode(), cwd=tmp)
        for profile in ("alpine-x64", "alpine-arm64"):
            for choice in ("auto", "emulated", "hardware"):
                compare("engine", json.dumps(dict(profiles[profile], accel=choice)).encode(), cwd=tmp)
            for engine in (None, "tcg", "kvm", "hvf", "whpx", "unknown"):
                memory = dict(file="old.vmss", shared=False, accelerator=engine)
                compare("engine", json.dumps(dict(profiles[profile], accel="auto", saved_state=memory)).encode(), cwd=tmp)
        guests = ["windows-xp"]
        for guest, arch in [("alpine-x64", "x86_64"), ("alpine-arm64", "aarch64")]:
            binary = shutil.which(f"qemu-system-{arch}")
            if binary and (Path(binary).parent.parent / "share/qemu" / f"edk2-{arch}-code.fd").is_file():
                guests.append(guest)
        for guest in guests:
            folder = root / guest
            folder.mkdir()
            config = profiles[guest]
            disk = folder / "café, test.qcow2"
            subprocess.run(["qemu-img", "create", "-q", "-f", "qcow2", disk, "128M"], check=True, timeout=30)
            config.update(nics=[], memory_mib=256, sound=False,
                          disks=[dict(id="disk0", file=disk.name, independent=False,
                                      bus="ide" if guest == "windows-xp" else "virtio")])
            key = uuid.UUID(config["id"]).hex.encode()
            check_packed_start(folder, config, key)
            saved = folder / "saved.ftvm"
            saved.write_text(json.dumps(config), encoding="utf-8")
            if run(PROGRAMS[1], "saved", b"0" * 32, folder)[0] != (b"refused", b""):
                raise ValueError("Accepted a changed VM identity")
            if guest == "windows-xp":
                check_shared_reservation(folder, key)
                check_failed_start(folder, key)
                before = saved.read_bytes()
                result, _ = run(PROGRAMS[1], "power-options", key, folder)
                options = json.loads(saved.read_bytes())["options"]
                expected = dict(config["options"], on_power_off="take-snapshot", full_screen_on_power_on=True,
                                autofit_guest=False, match_scaling=False, close_tab_on_power_off=False, copy_paste=True)
                if result != (b"running", b"") or options != expected:
                    raise ValueError(f"Power settings mismatch {result}")
                hardware = dict(config, cpu=dict(config["cpu"], cores=config["cpu"]["cores"] + 1),
                                memory_mib=512, sound=True, accel="emulated", firmware="bios",
                                display=dict(config["display"], adapter="vga"), options=expected)
                if json.loads(saved.read_bytes()) != hardware:
                    raise ValueError("Offline hardware edits changed unexpected fields")
                compare_plan(saved.read_bytes(), folder)
                saved.write_bytes(before)
            output, _ = run(PROGRAMS[1], "saved", key, folder)
            if output != (b"prelaunch\nrunning\npaused\nrunning\n", b""):
                raise ValueError(f"Unexpected saved lifecycle for {guest}: {output}")
            if guest == "alpine-arm64":
                accelerators = check_acceleration(folder, config, key)
            subprocess.run(["qemu-img", "check", "-q", disk], check=True, timeout=30)
        config = profiles["windows-xp"]
        config.update(drives=[dict(id="cd0", media=dict(kind="none"), connect_at_power_on=True)],
                      nics=[dict(id="net0", model="e1000", network=dict(kind="host-only"),
                                 mac="52:54:00:12:34:56", connect_at_power_on=False, forwards=[])],
                      future={"large": 2**64 - 1})
        folder = root / "windows-xp"
        saved = folder / "saved.ftvm"
        saved.write_text(json.dumps(config), encoding="utf-8")
        (folder / "café, test.iso").write_bytes(bytes(2048 * 32))
        original = saved.read_bytes()
        key = uuid.UUID(config["id"]).hex.encode()
        reference, _ = run(PROGRAMS[0], "offline-devices", key, folder)
        expected = json.loads(saved.read_bytes())
        saved.write_bytes(original)
        result, _ = run(PROGRAMS[1], "offline-devices", key, folder)
        edited = json.loads(original)
        edited["drives"][0]["connect_at_power_on"] = False
        edited["nics"][0]["connect_at_power_on"] = True
        if (reference != (b"", b"") or result != reference or json.loads(saved.read_bytes()) != edited
                or any(expected[k] != edited[k] for k in ("drives", "nics"))):
            raise ValueError("Offline device edits failed or modified unrelated configuration")
        saved.write_bytes(original)
        for connected in (True, False):
            png = folder / "screen.png"
            png.unlink(missing_ok=True)
            output, _ = run(PROGRAMS[1], "devices", uuid.UUID(config["id"]).hex.encode(), folder)
            if output != (b"running", b"") or not png.read_bytes().startswith(b"\x89PNG\r\n\x1a\n"):
                raise ValueError(f"Device commands or screenshot failed: {output}")
            config["nics"][0]["connect_at_power_on"] = connected
            config["drives"][0]["connect_at_power_on"] = False
            if json.loads(saved.read_bytes()) != config:
                raise ValueError("Unexpected machine file after device edits")
        check_device_rollback(folder, config)
        return [f"saved-{guest}" for guest in guests] + ["devices", "offline-devices", "inspector-monitor", "packed-launch"] + accelerators


def check_device_rollback(folder, config):
    # Fail the atomic replacement after QEMU accepts an insert into an empty drive.
    config["drives"][0].update(kind="floppy", id="floppy0", connect_at_power_on=True)
    saved = folder / "saved.ftvm"
    saved.write_text(json.dumps(config), encoding="utf-8")
    original = saved.read_bytes()
    image = folder / "café, test.iso"
    target = image.rename(folder / "readonly.img")
    target.chmod(0o444)
    image.symlink_to(target)
    tool = folder / "qemu-system-x86_64"
    tool.write_text(f"#!{sys.executable}\n" + r"""
import json, sys
from pathlib import Path
saved = Path("saved.ftvm")
print('{"QMP":{}}', flush=True)
for line in sys.stdin:
    with open("commands", "a", encoding="utf-8") as log:
        log.write(line)
    msg = json.loads(line)
    op, args = msg["execute"], msg["arguments"]
    key = "return"
    if op == "blockdev-change-medium":
        if args["filename"].endswith(".missing") or args["id"].endswith("-boot-dev"):
            key = "error"
        else:
            saved.rename("original")
            saved.mkdir()
    if op == "eject" and args["id"] == "floppy0-dev":
        saved.rmdir()
        Path("original").rename(saved)
    if op == "cont":
        print('{"event":"VSERPORT_CHANGE","data":{"id":"tools-port","open":true}}')
    if op == "blockdev-change-medium" and args["filename"].endswith(".missing"):
        print('RT_CHANGE","data":{"id":"tools-port","open":false}}')
    print(json.dumps({"id":msg["id"], key:{}}), flush=True)
    if op == "cont":
        print('{"event":"VSERPO', end="", flush=True)
    if op == "quit":
        break
""", encoding="utf-8")
    tool.chmod(0o700)
    proc = subprocess.run([PROGRAMS[1], "devices"], cwd=folder, input=uuid.UUID(config["id"]).hex.encode(),
                          capture_output=True, check=True, timeout=30,
                          env=dict(os.environ, PATH=str(folder) + os.pathsep + os.environ["PATH"]))
    commands = [json.loads(line) for line in (folder / "commands").read_text().splitlines()]
    ops = [msg["execute"] for msg in commands]
    if (ops[:3] != ["qmp_capabilities", "set_link", "cont"] or
            commands[1]["arguments"] != {"name": "net0-dev", "up": False}):
        raise ValueError("Disconnected link was not restored before guest execution")
    if (ops[3:5] != ["blockdev-change-medium"] * 2 or commands[4]["arguments"]["id"] != "floppy0-dev" or
            commands[4]["arguments"]["read-only-mode"] != "read-only" or
            proc.stdout != b"Could not save the device change." or proc.stderr or saved.read_bytes() != original):
        raise ValueError("Read-only floppy or failed device save rollback mismatch")


def check_failed_start(folder, key):
    # Keep each mock alive even after replying. The owner must terminate and reap it.
    tool = folder / "qemu-system-x86_64"
    for phase in ("exit", "greeting", "capabilities", "display"):
        tool.write_text(f"""#!{sys.executable}
import json, os, sys, time
from pathlib import Path
Path('pid').write_text(str(os.getpid()))
if '-blockdev' in sys.argv:
    node = json.loads(sys.argv[sys.argv.index('-blockdev') + 1])
    Path('socket-path').write_text(node['server']['path'])
if '{phase}' == 'exit':
    sys.exit(1)
print('{{}}' if '{phase}' == 'greeting' else '{{"QMP":{{}}}}', flush=True)
for line in sys.stdin:
    msg = json.loads(line)
    answer = 'error' if '{phase}' == 'capabilities' else 'return'
    print(json.dumps({{'id':msg['id'], answer:{{}}}}), flush=True)
    if msg['execute'] == 'quit':
        break
time.sleep(90)
""", encoding="utf-8")
        tool.chmod(0o700)
        proc = subprocess.run([PROGRAMS[1], "saved"], cwd=folder, input=key, capture_output=True,
                              env=dict(os.environ, PATH=str(folder) + os.pathsep + os.environ["PATH"]), timeout=30)
        if (folder / "Custom VM.brimg").exists():
            record = folder / "socket-path"
            path = Path(record.read_text())
            if path.parent.exists() or path.parent.parent.exists():
                raise ValueError(f"Compressed server directory survived failed {phase}")
            record.unlink()
        pid = folder / "pid"
        try:
            os.kill(int(pid.read_text()), 0)
        except ProcessLookupError:
            pid.unlink()
        else:
            raise ValueError(f"Child survived failed {phase}")
        if phase != "display" and proc.stdout != b"refused":
            raise ValueError(f"Unexpected {phase} result")
        if phase == "display" and proc.stdout.startswith(b"prelaunch"):
            raise ValueError("Missing display accepted")
    tool.unlink()


def main():
    if sys.stderr.isatty():
        title = " 🩸  EmuPilot BLOOD   /   EXPERIMENTAL BENCHMARKS "
        if "NO_COLOR" not in os.environ and os.environ.get("TERM") != "dumb":
            title = f"\033[1;97;48;2;153;10;44m{title}\033[0m"
        print(title, file=sys.stderr)
    parser = argparse.ArgumentParser()
    parser.add_argument("--samples", type=int, default=5)
    parser.add_argument("--require-qemu", action="store_true")
    args = parser.parse_args()
    if args.samples < 1:
        parser.error("samples must be positive")
    rng = random.Random(37)
    for n in [*range(10), 63, 64, 65, 255, 256, 257, 65537]:
        data = rng.randbytes(n)
        compare("encode", data)
        encoded = base64.b64encode(data)
        compare("decode", encoded)
        compare("decode", encoded[:n] + b" \t\n\r\f" + encoded[n:])
    for data in [b"=", b"a", b"AA", b"Zm9v!", b"Zg==x", b"\v", b"Zg====", b"Zm 9v\n"]:
        compare("decode", data)
    printable = bytes(range(32, 127))
    keys = b"\n".join([bytes([c]) for c in printable] +
                      [f"F{i}".encode() for i in range(27)] +
                      ["Kp0".encode(), b"ctrl++", b"ctrl+CTRL+z", b" Alt + F4 ", b"Page_Down",
                       b"Super_L", b"ctrl+nothing", b"ArrowLeft", b"ctrl+shift+Escape", b""])
    compare("keys", keys)
    for data in [b"", printable, b"aB \"\r\n\t\b", b"\r", "ß".encode()]:
        compare("type", data)
    for name in ["", " ", ".", "..", "linux", "aux", "auxiliary", "CON.img", "prn", "nUl", "COM0",
                 "Lpt9.txt", "COM10", "a.", " a", "a ", "/tmp", "a\\b", "A:B", "a/b", "a/..",
                 "a" * 81, "🦀" * 80, "🦀" * 81, "é" * 42, "X" * 72 + "αβγ", "\u3000a", "a\u00a0",
                 "ff:ff:ff:ff:ff:ff", "52:54:00:AF:22:3c", "00:00:00:00:00:00", "0:00:00:00:00:00",
                 "00:00:00:00:00:gg", "02:00:00:00:00:00:", "00:00:00:00:00:é",
                 *[f"a{c}b" for c in '<>:"/\\|?*\0\t\r\n\x7f\x85\x9f']]:
        compare("model", name.encode())
    compare_library()
    compare_configs()
    compare_discs()
    compare("workspace", b"")
    compare_inspector()
    compare_packed_index()
    compare("catalog", b"")
    compare("cloud", b"")
    check_cloud(PROGRAMS)
    rows = run(PROGRAMS[0], "catalog", b"", None)[0][0].decode().splitlines()
    ids = [row.split("|")[0] for row in rows]
    check_host_audio()
    compare_creation(ids)
    compare_guest_power()
    check_creation_failure()
    compare("hardware", "\n".join(ids + ["unknown", ""]).encode())
    labels = ["CCCOMA_A64FRE", "SSS_X64FREE", "IR5_X64FRE", "GRMCPRXFRER",
              "GRMCULFRER", "WXPVOL", "W2P", "WIN_98", "FD14", "ARCH_202612",
              "Rocky", "SUSE", "OMNIOS", "AlmaLinux", "FreeDOS", "Windows XP x64.iso",
              "windows_7_x86.iso", "Windows 7 x64", "Файл", "", "custom.iso"]
    labels.extend(ids)
    labels.extend(row.split("|")[1] for row in rows)
    media = "\n".join(label + arch for label in labels
                      for arch in ["", "-aarch64", "-x86_64", "-i386", "-arm64"]).encode()
    compare("media", media)
    live = []
    if os.name == "posix" and shutil.which("qemu-img"):
        live.extend(["cloud-install", "cloud-packed"])
    for mode, binary in [("vm-arm64", "qemu-system-aarch64"), ("vm-x64", "qemu-system-x86_64")]:
        if not shutil.which(binary):
            if args.require_qemu:
                raise SystemExit(f"Missing {binary}")
            continue
        with tempfile.TemporaryDirectory() as tmp:
            compare(mode, b"", cwd=tmp)
            states = run(PROGRAMS[1], mode, b"", tmp)[0][0].splitlines()
            if states[:3] != [b"prelaunch", b"running", b"paused"] or len(states) != 4:
                raise ValueError(f"Unexpected QEMU states: {states}")
            live.append(mode)
            compare_live_reports(binary, "virt" if mode == "vm-arm64" else "pc", tmp)
            live.append(mode + "-reports")
    if shutil.which("qemu-img") and shutil.which("qemu-io"):
        if os.name == "posix" and shutil.which("qemu-system-x86_64"):
            compare_networks()
            live.append("network")
            live.extend(check_saved())
            check_memory()
            live.extend(["snapshot-memory", "suspend-resume"])
            check_auto_protect()
            live.append("auto-protect")
            check_live_delete()
            live.extend(["snapshot-live-delete", "snapshot-live-clone"])
        compare_creation(ids, {row.split("|")[0]: int(row.split("|")[6]) << 30 for row in rows})
        live.append("create-disks")
        compare_drafts()
        live.extend(["draft", "packed"])
        live.append(compare_storage())
        live.append("storage")
        compare_imports()
        live.extend(["import", "import-packed"])
        compare_exports()
        live.extend(["export", "disk-conversion", "disk-compaction", "store-changes"])
        if os.name == "posix" and shutil.which("qemu-system-x86_64"):
            live.append("packed-live-merge")
        compare_clones()
        live.append("clone")
        compare_deletions()
        live.append("delete-machine")
        compare_snapshots()
        live.extend(["snapshot", "power-off-policy"])
        results = []
        for program in PROGRAMS:
            with tempfile.TemporaryDirectory() as tmp:
                results.append(run(program, "disk", b"", tmp)[0])
                for image in ["base.qcow2", "layer.qcow2", "flat.qcow2"]:
                    subprocess.run(["qemu-img", "check", "-q", image], cwd=tmp, check=True, timeout=30)
                    # Check guest-visible bytes independently of either implementation.
                    subprocess.check_output(["qemu-img", "convert", "-O", "raw", image, "check.raw"],
                                                  cwd=tmp, timeout=30)
                    expected = bytearray(8 << 20)
                    expected[:4096] = bytes([0x57]) * 4096
                    if image != "base.qcow2":
                        expected[65536:69632] = bytes([0xa3]) * 4096
                    if (Path(tmp) / "check.raw").read_bytes() != expected:
                        raise ValueError(f"{program.name} lost data in {image}")
                    (Path(tmp) / "check.raw").unlink()
                subprocess.run(["qemu-img", "compare", "-q", "layer.qcow2", "flat.qcow2"],
                               cwd=tmp, check=True, timeout=30)
        if results[0] != results[1]:
            raise ValueError(f"Disk state mismatch: {results}")
        live.append("disk")
    elif args.require_qemu:
        raise SystemExit("Missing qemu-img or qemu-io")
    for flags in range(8):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / "qemu"
            (directory / "share").mkdir(parents=True)
            names = [("old", "arm"), ("new", "aarch64"), ("pc", "i386")]
            available = ""
            for bit, (flag, arch) in enumerate(names):
                if flags & (1 << bit):
                    (directory / "share" / f"edk2-{arch}-vars.fd").touch()
                    available += " " + flag
            for firmware in ["arm", "x86", "bios", "arm bios"]:
                compare("settings", (firmware + available).encode(), cwd=directory)
    payload = rng.randbytes(4 * 1024 * 1024)
    report = {"hardware_plans": ["WHPX", "HVF" if platform.system() == "Darwin" else "KVM"],
              "live_qemu": live, "guest_profiles": len(ids), "platform": platform.platform(), "samples": args.samples, "median_wall_ms": {}}
    for mode, data in [("encode", payload), ("decode", base64.b64encode(payload)),
                       ("keys", keys * 128), ("type", printable * 2048), ("media", media)]:
        report["median_wall_ms"][mode] = compare(mode, data, args.samples)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
