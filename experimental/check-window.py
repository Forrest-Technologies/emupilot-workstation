"""Exercise the Metal or Linux Vulkan window using private, disposable library fixtures."""
import json
import os
from pathlib import Path
import socket
import shutil
import struct
import time
import sys
import subprocess
import tempfile
import zlib

BUILD = Path(__file__).resolve().parents[1] / "target/experimental"


def fits_control(sample, background, x, y, span, depth):
    mid = y + depth // 2
    return not (sample(x + 6, y + 1) == background or sample(x + 6, y + depth - 2) == background
            or sample(x + 6, y - 2) != background or sample(x + 6, y + depth + 1) != background
            or sample(x - 3, mid) != background or sample(x + 2, mid) == background
            or sample(x + span - 4, mid) == background or sample(x + span + 3, mid) != background)


def check_control_fixture():
    def rectangle(top, bottom):
        return lambda x, y: 8 <= x < 108 and top <= y < bottom

    for top, bottom in [(239, 267), (236, 267), (239, 270)]:
        expected = (top, bottom) == (239, 267)
        if fits_control(rectangle(top, bottom), False, 8, 239, 100, 28) != expected:
            raise ValueError(f"Unexpected controller bounds verdict for {top} to {bottom}")


def check_geometry(preview, width, height, create=False):
    """Match desktop workspace_geometry in logical points, ignoring glyph rasterization."""
    bitmap = preview.with_suffix(".bmp")
    if sys.platform == "linux":
        from PIL import Image
        with Image.open(preview) as image:
            image.convert("RGB").save(bitmap)
    else:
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
    # The Blood identity must remain visible inside the existing Rust chrome.
    # Allow renderer-specific antialiasing and colour conversion at glyph edges.
    def crimson(x, y):
        blue, green, red = sample(x, y)
        return red > 175 and red - green > 55 and blue > green

    blue, green, red = bar
    if not red > blue > green or red - green < 15:
        raise ValueError("Blood toolbar lost its burgundy background")
    drop = sum(crimson(x, y) for x in range(3, 31) for y in range(3, 31))
    pulse = sum(min(sample(x, y)) > 210 for x in range(10, 24) for y in range(13, 24))
    if not 135 <= drop <= 320 or pulse < 7:
        raise ValueError(f"Missing Blood drop or pulse at {width}x{height}")
    label = sum(crimson(x, y) for x in range(width - 210, width - 4)
                for y in range(status + 3, height - 3))
    if label < 100:
        raise ValueError(f"Missing experimental status label at {width}x{height}")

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
    if create:
        # See creation_geometry in crates/desktop/src/tests.rs. Test both
        # edges of controls while allowing for font metrics and corner radii.
        for x, y, span, depth in [(8, 69, 224, 28), (56, 106, 288, 21),
                                  (116, 137, 40, 28), (116, 171, 44, 28), (116, 205, 40, 28),
                                  (8, 147, 100, 8), (8, 181, 100, 8), (8, 215, 100, 8),
                                  (8, 239, 100, 28), (8, 280, 14, 14), (129, 307, 37, 28),
                                  (8, 361, 303, 28), (8, 402, 14, 14),
                                  (8, 429, 165, 28), (8, 463, 114, 28)]:
            if y + depth >= tabs:
                continue
            if not fits_control(sample, background, x, y, span, depth):
                raise ValueError(f"Creation control shifted at {x},{y} in {width}x{height}")
        return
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


def check_clipboard_conversion(preview):
    # Use the production AppKit conversion with a private, disposable pasteboard.
    source = (Path(__file__).parent / "workstation/devices.blood").read_text()
    arguments = json.loads(source.split("cmd.args = ", 1)[1].split("\n    cmd.timeout_ns", 1)[0])
    board = arguments.index("const board = $.NSPasteboard.generalPasteboard")
    for kind in ("PNG", "TIFF", "empty"):
        args = arguments.copy()
        setup = "const board = $.NSPasteboard.pasteboardWithUniqueName; try {"
        if kind != "empty":
            data = f"$.NSData.alloc.initWithContentsOfFile({json.dumps(str(preview))})"
            if kind == "TIFF":
                data = f"$.NSBitmapImageRep.imageRepWithData({data}).TIFFRepresentation"
            setup += f"board.setDataForType({data}, $.NSPasteboardType{kind});"
        args[board] = setup
        args[-1] = "} finally { board.releaseGlobally } }"
        if "generalPasteboard" in "".join(args):
            raise ValueError("Clipboard fixture must be isolated")
        proc = subprocess.run(["/usr/bin/osascript", *args], capture_output=True, timeout=8, check=True)
        if proc.stderr or (proc.stdout if kind == "empty" else proc.stdout[:24] != preview.read_bytes()[:24]):
            raise ValueError(f"Unexpected {kind} clipboard conversion")


def check_guest_clipboard(preview):
    source = (Path(__file__).parent / "workstation/devices.blood").read_text()
    body = source.split("fn begin_guest_image(", 1)[1]
    args = json.loads(body.split("cmd.args = ", 1)[1].split("\n    cmd.timeout_ns", 1)[0])
    board = args.index("const board = $.NSPasteboard.generalPasteboard")
    args[board] = "const board = $.NSPasteboard.pasteboardWithUniqueName; try {"
    args[-1] = "} finally { board.releaseGlobally } }"
    written = args.index("if (board.setDataForType(encoded, $.NSPasteboardTypePNG)) return 'copied'")
    args[written] = ("if (board.setDataForType(encoded, $.NSPasteboardTypePNG) && "
                     "board.dataForType($.NSPasteboardTypePNG).isEqualToData(encoded)) return 'copied'")
    if "generalPasteboard" in "".join(args):
        raise ValueError("Guest clipboard fixture must be isolated")
    for data, grant, expected in [(preview.read_bytes(), b"Y", b"Rcopied\n"),
                                  (preview.read_bytes(), b"", b"R"), (b"invalid", b"Y", b"")]:
        proc = subprocess.run(["/usr/bin/osascript", *args, str(len(data))], input=data + grant, capture_output=True, timeout=8, check=True)
        if proc.stderr or proc.stdout != expected:
            raise ValueError("Unexpected guest image clipboard result")

    # Same non-opaque RGBA pair as desktop/src/clipboard.rs.
    def chunk(tag, body):
        return struct.pack(">I", len(body)) + tag + body + struct.pack(">I", zlib.crc32(tag + body))

    pixels = bytes.fromhex("ff2080e010305070")
    header = struct.pack(">IIBBBBB", 2, 1, 8, 6, 0, 0, 0)
    png = (bytes.fromhex("89504e470d0a1a0a") + chunk(b"IHDR", header)
           + chunk(b"IDAT", zlib.compress(bytes([0]) + pixels)) + chunk(b"IEND", b""))
    args[written] = ("if (!board.setDataForType(encoded, $.NSPasteboardTypePNG)) return; "
                     "const rep = $.NSBitmapImageRep.imageRepWithData(board.dataForType($.NSPasteboardTypePNG)); "
                     "let values = []; for (let x=0;x<2;x++) { const c = rep.colorAtXY(x,0); "
                     "values.push(c.redComponent,c.greenComponent,c.blueComponent,c.alphaComponent) } "
                     "return values.map(v => Math.round(v*255)).join(',')")
    proc = subprocess.run(["/usr/bin/osascript", *args, str(len(png))], input=png + b"Y",
                          capture_output=True, timeout=8, check=True)
    if proc.stderr or proc.stdout != b"R" + b",".join(str(c).encode() for c in pixels) + b"\n":
        raise ValueError(f"Unexpected guest RGBA pixels {proc.stdout!r}")


def check_disk_server(program, structured=False):
    """Exercise the desktop executable's private NBD connection without a VM."""
    size = 131072
    key = bytes(range(16))
    pattern = bytes(range(16)) * 8192
    stream = bytes.fromhex("53ffff01003e80d3c48331a87a1f00482c6a1e593d7b0f")
    raw = bytes([79]) * size
    payload = bytearray()
    index = bytearray()
    for number, data in enumerate([stream, None, raw, stream[:8], bytes.fromhex("53feff010002201e0b04f73e00"),
                                   bytes.fromhex("530000020002201e0b44f73e00"), b"\x11" + stream,
                                   b"\x07" + stream, stream, raw]):
        if data is not None:
            index.extend(struct.pack("<QQII", number, 8192 + len(payload), len(data), zlib.crc32(data) ^ (number >= 8)))
            payload.extend(data)
    header = struct.pack("<8sII16sQQQQI8x", b"EPBRDISK", 1, size, key, 1, size * 10,
                         8192 + len(payload), len(index), zlib.crc32(index))
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        base = Path(tmp) / "disk.brimg"
        base.write_bytes(header + struct.pack("<I", zlib.crc32(header)) + bytes(8192 - 80) + payload + index)
        with subprocess.Popen([program, "--disk-server", base], cwd=tmp,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as server:
            try:
                address = Path(tmp) / "emupilot.sock"
                end = time.monotonic() + 15
                while not address.exists() and time.monotonic() < end and server.poll() is None:
                    time.sleep(.01)
                with socket.socket(socket.AF_UNIX) as client:
                    client.settimeout(10)
                    client.connect(str(address))

                    def expect(data):
                        received = bytearray()
                        while len(received) < len(data):
                            part = client.recv(len(data) - len(received))
                            if not part:
                                raise ValueError("Short packed disk response")
                            received.extend(part)
                        if received != data:
                            raise ValueError(f"Unexpected packed disk response on {len(data)} bytes")

                    def reject_unknown_export(name, data):
                        client.sendall(b"IHAVEOPT" + struct.pack(">II", 7, len(name)) + name)
                        expect(struct.pack(">QIII", 0x3e889045565a9, 7, 0x80000006, len(data)) + data)

                    expect(b"NBDMAGICIHAVEOPT\x00\x03")
                    client.sendall(struct.pack(">I", 3))
                    if structured:
                        client.sendall(b"IHAVEOPT" + struct.pack(">II", 8, 0))
                        expect(struct.pack(">QIII", 0x3e889045565a9, 8, 1, 0))
                        name = struct.pack(">I", 32) + key.hex().encode()
                        query = name + struct.pack(">II", 1, 15) + b"base:allocation"
                        client.sendall(b"IHAVEOPT" + struct.pack(">II", 10, len(query)) + query)
                        expect(struct.pack(">QIIII", 0x3e889045565a9, 10, 4, 19, 1) + b"base:allocation")
                        expect(struct.pack(">QIII", 0x3e889045565a9, 10, 1, 0))
                    reject_unknown_export(struct.pack(">I", 5) + b"other\0\0", b"There is no such disk here.")
                    client.sendall(b"IHAVEOPT" + struct.pack(">III", 7, 38, 32) + key.hex().encode() + b"\0\0")
                    for kind, info in [(3, struct.pack(">HQH", 0, 10 * size, 7)),
                                       (3, struct.pack(">HIII", 3, 1, 4096, 33554432)), (1, b"")]:
                        expect(struct.pack(">QIII", 0x3e889045565a9, 7, kind, len(info)) + info)

                    def request(op, offset, length, error=0, data=b""):
                        client.sendall(struct.pack(">IHHQQI", 0x25609513, 0, op, 42, offset, length))
                        if op == 1:
                            client.sendall(bytes(length))
                        if structured and op == 0:
                            payload = struct.pack(">IH", error, 0) if error else struct.pack(">Q", offset) + data
                            kind = 0x8001 if error else 1
                            expect(struct.pack(">IHHQI", 0x668e33ef, 1, kind, 42, len(payload)) + payload)
                        elif op != 2:
                            expect(struct.pack(">IIQ", 0x67446698, error, 42) + data)

                    request(0, 0, size * 3, data=pattern + bytes(size) + raw)
                    request(0, size - 9, 12, data=pattern[-9:] + bytes(3))
                    request(1, 0, 512, 1)
                    request(3, 0, 0)
                    request(0, 2**64 - 1, 1, 22)
                    for i in range(3, 10):
                        request(0, i * size, 1, 5)
                    request(0, 0, 16, data=pattern[:16])
                    request(7, 0, 0, 22)
                    if structured:
                        for flags, runs in [(0, [9, 0, size, 3, 2 * size - 9, 0]), (8, [9, 0])]:
                            client.sendall(struct.pack(">IHHQQI", 0x25609513, flags, 7, 99, size - 9, 3 * size))
                            payload = struct.pack(">I" + "I" * len(runs), 1, *runs)
                            expect(struct.pack(">IHHQI", 0x668e33ef, 1, 5, 99, len(payload)) + payload)
                    else:
                        request(7, 0, size, 22)
                    request(2, 0, 0)
                if server.communicate(timeout=10) != (b"", b"") or server.returncode:
                    raise ValueError("Packed disk server failed or emitted diagnostics")
            finally:
                if server.poll() is None:
                    server.kill()


def check_agents(program, source, reference=None):
    import hashlib
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp).resolve()
        library = home / "library"
        library.mkdir()
        names = ["Alpine Linux ARM64", "Windows 11 x64"]
        machines = []
        for name in names:
            file = name + ".ftvm"
            config = json.loads((source / file).read_bytes())
            if not machines:
                config["disks"] = [{"id": "disk0", "bus": "virtio", "file": "data.raw"}]
                with (library / "data.raw").open("wb") as disk:
                    disk.write(b"QFI\xfb")
                    disk.truncate(3 << 30)
                if reference and shutil.which("qemu-img"):
                    subprocess.run(["qemu-img", "create", "-q", "-f", "qcow2", library / "test.qcow2", "7G"],
                                   timeout=10, check=True)
                    config["disks"].append({"id": "disk1", "bus": "nvme", "file": "test.qcow2"})
                config["nics"] = [{"id": "net0", "model": "virtio", "mac": "52:54:00:01:02:03",
                                   "network": {"kind": "nat"}, "connect_at_power_on": False,
                                   "forwards": [{"host_port": 8200, "guest_port": 80, "udp": True}]}]
                config["drives"] = [{"id": "cd0", "media": {"kind": "image", "path": "test.iso"}}]
                config["options"]["shared_folders"] = {"enabled": True, "folders": [
                    {"name": "Visible", "path": str(home), "read_only": True},
                    {"name": "Hidden", "path": str(home / "hidden"), "enabled": False}]}
            machines.append(config)
            (library / f"machine{len(machines)-1}.ftvm").write_text(json.dumps(config))
        env = {**os.environ, "EMUPILOT_BLOOD_HOME": str(home), "EMUPILOT_BLOOD_LIBRARY": str(library)}
        path = Path(f"/tmp/ep-blood-{os.geteuid()}") / f"mcp-{hashlib.sha256(os.fsencode(home)).hexdigest()[:32]}.sock"
        prefs = home / ".blood-preferences.json"
        for enabled, policy in [(True, "allow"), (True, "ask"), (False, "allow")]:
            rules = {"enabled": enabled, "operate": policy, "machines": {machines[1]["id"]: {"operate": "deny"}}}
            prefs.write_text(json.dumps({"agents": rules}))
            # Simulated frame rates differ across Metal and Vulkan. End the run
            # after the final reply instead of racing a platform-specific frame count.
            stop = home / f"stop-{enabled}-{policy}"
            env["EMUPILOT_BLOOD_STOP_FILE"] = str(stop)
            cmd = [program, "--headless-render", home / "test.png", "--frames", "3000000"]
            with subprocess.Popen(cmd, cwd=home, env=env, stdin=subprocess.DEVNULL) as desktop:
                try:
                    until = time.monotonic() + 15
                    while not path.exists() and desktop.poll() is None and time.monotonic() < until:
                        time.sleep(0.005)
                    if not path.is_socket() or path.stat().st_mode & 0o077:
                        raise ValueError("Private MCP socket not available")
                    with socket.socket(socket.AF_UNIX) as link:
                        link.settimeout(5)
                        link.connect(str(path))
                        link.sendall(b'{"id":"split",')
                        time.sleep(0.02)
                        link.sendall(b'"method":"ping"}\ninvalid\n{"method":"resources/list","id":2}\n')
                        with link.makefile("rb") as responses:
                            a, b, c = [json.loads(responses.readline()) for _ in range(3)]
                        if a["id"] != "split" or b["error"]["code"] != -32700:
                            raise ValueError("MCP framing error")
                        expected = [machines[0]["name"]] if enabled else []
                        if [item["name"] for item in c["result"]["resources"]] != expected:
                            raise ValueError("MCP resource permissions differ")
                    messages = [{"id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}},
                                {"method": "notifications/initialized"},
                                {"id": 2, "method": "tools/call", "params": {"name": "list_vms"}}]
                    read = {"id": 4, "method": "resources/read", "params": {"uri": "vm://"+machines[0]["id"]}}
                    if enabled and policy == "ask":
                        with socket.socket(socket.AF_UNIX) as client:
                            client.settimeout(5)
                            client.connect(str(path))
                            cancel = {"method": "notifications/cancelled", "params": {"requestId": 4}}
                            client.sendall((json.dumps(read)+"\n"+json.dumps(cancel)+"\n").encode())
                            with client.makefile("rb") as pending:
                                rejection = json.loads(pending.readline())
                            if "error" not in rejection or "contents" in rejection:
                                raise ValueError("Canceled request released a summary")
                        # Leave an earlier prompt outstanding while a second client
                        # cancels its own read through stdio. Closing the first
                        # connection must discard its unanswered request.
                        with socket.socket(socket.AF_UNIX) as first:
                            first.connect(str(path))
                            first.sendall((json.dumps(read)+"\n").encode())
                            with subprocess.Popen([program, "mcp"], cwd=home, env=env, stdin=subprocess.PIPE,
                                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as relay:
                                try:
                                    relay.stdin.write(json.dumps(read)+"\n")
                                    relay.stdin.flush()
                                    time.sleep(0.18)
                                    follow = json.dumps(cancel)+"\n"+json.dumps({"id": 5, "method": "ping"})
                                    data, errors = relay.communicate(follow, timeout=8)
                                    rejected, pong = [json.loads(line) for line in data.splitlines()]
                                    if relay.returncode or errors or rejected.get("id") != 4 or "error" not in rejected or "result" in rejected:
                                        raise ValueError("MCP stdio cancellation failed")
                                    if pong.get("id") != 5 or "result" not in pong:
                                        raise ValueError("MCP stdio relay lost the following request")
                                finally:
                                    if relay.poll() is None:
                                        relay.terminate()
                    else:
                        messages.append(read)
                    first_extra = sum("id" in message for message in messages)
                    messages.append({"id": 20, "method": "tools/list"})
                    samples = [{}, None, [], {"extra": 1}, 1, ["a"], True, "雪"*70,
                               [1e-7, {"z": "two words", "a": [None, False]}], 1e20]
                    for idx, sample in enumerate(samples, 21):
                        messages.append({"id": idx, "method": "tools/call",
                                         "params": {"name": "list_vms", "arguments": sample}})
                    # Feed the literal duplicate to Blood. The reference harness
                    # takes a JSON object, so give it the parsed equivalent.
                    duplicate = '{"id":31,"method":"tools/call","params":{"name":"list_vms","arguments":[{"a":1,"a":2}]}}'
                    messages.append(json.loads(duplicate))
                    detail_args = [{"vm": names[1]}, {"vm": False}, {"unknown": 1}, {"log_lines": -1},
                                   {"log_lines": None}, {"log_lines": "3"}, 7, ["missing", 4]]
                    if policy == "allow":
                        detail_args.extend([{}, {"vm": names[0].upper()}, {"vm": machines[0]["id"]}])
                    for idx, args in enumerate(detail_args, 32):
                        messages.append({"id": idx, "method": "tools/call",
                                         "params": {"name": "get_vm", "arguments": args}})
                    wire = "".join((duplicate if m.get("id") == 31 else json.dumps(m))+"\n" for m in messages)
                    reply = subprocess.run([program, "mcp"], cwd=home, env=env, check=False, timeout=10,
                                           input=wire, capture_output=True, text=True)
                    if reply.returncode:
                        raise ValueError(f"MCP relay failed for {enabled=} {policy=}, desktop exit={desktop.poll()}, "
                                         f"socket={path.is_socket()}, replies={len(reply.stdout.splitlines())}, "
                                         f"stderr={reply.stderr.strip()}")
                    answers = [json.loads(line) for line in reply.stdout.splitlines()]
                    extra_answers = answers[first_extra:]
                    inventory_count = 2 + len(samples)
                    if len(extra_answers) != inventory_count + len(detail_args):
                        raise ValueError("Missing MCP tool descriptions or argument checks")
                    if [item["name"] for item in extra_answers[0]["result"]["tools"]] != ["list_vms", "get_vm", "compact_disk"]:
                        raise ValueError("Unexpected Blood tool list")
                    for idx, entry in enumerate(extra_answers[1:inventory_count]):
                        if entry["result"]["isError"] != (not enabled or idx >= 3):
                            raise ValueError("Incorrect inventory argument validation")
                    for idx, row in enumerate(extra_answers[inventory_count:]):
                        if row["result"]["isError"] != (not enabled or idx < 8):
                            raise ValueError(f"Incorrect settings result for {detail_args[idx]} {row}")
                    answers = answers[:first_extra]
                    hello, listing = [row["result"] for row in answers[:2]]
                    if enabled and policy == "allow":
                        if json.loads(answers[2]["result"]["contents"][0]["text"])["id"] != machines[0]["id"]:
                            raise ValueError("Wrong machine in MCP summary")
                    if not enabled and "error" not in answers[2]:
                        raise ValueError("Disabled MCP exposed a summary")
                    if reply.stderr or hello["protocolVersion"] != "2024-11-05" or listing["isError"] == enabled:
                        raise ValueError("Bad MCP initialize or list_vms")
                    if enabled:
                        items = json.loads(listing["content"][0]["text"])["virtual_machines"]
                        if [item["name"] for item in items] != expected:
                            raise ValueError("MCP exposed a denied machine")
                    if enabled and policy == "allow":
                        lines = ["QEMU 雪 "+str(i) for i in range(505)]
                        (library / "emupilot-workstation.log").write_bytes(b"x"*8388609+b"\n"+("\r\n".join(lines)+"\r\n").encode())
                        extra = [{"id":6,"method":"resources/templates/list"}]
                        for i, suffix in enumerate(["log", "screen", "bad"], 7):
                            extra.append({"id": i, "method": "resources/read", "params": {"uri": read["params"]["uri"]+"/"+suffix}})
                        # Both fixtures share a log filename. Require a unique owner
                        # even when the second machine is hidden by its permissions.
                        other = library / "machine1.ftvm"
                        blocked = subprocess.check_output([program, "mcp"], cwd=home, env=env, timeout=10,
                            input=(json.dumps(extra[1])+"\n").encode())
                        if "error" not in json.loads(blocked):
                            raise ValueError("MCP exposed a shared machine log")
                        settings = {"id": 45, "method": "tools/call", "params": {"name": "get_vm",
                                    "arguments": {"vm": names[0], "log_lines": 2}}}
                        def request_settings():
                            response = subprocess.run([program, "mcp"], cwd=home, env=env, timeout=10,
                                input=json.dumps(settings)+"\n", check=True, capture_output=True, text=True)
                            if response.stderr:
                                raise ValueError("Unexpected settings diagnostics")
                            return json.loads(response.stdout)["result"]
                        if not request_settings()["isError"]:
                            raise ValueError("Settings exposed a shared machine log")
                        other.rename(home / "hidden.ftvm")
                        details = request_settings()
                        if reference and shutil.which("qemu-img"):
                            disks = json.loads(details["content"][0]["text"])["disks"]
                            if [d.get("size_gb") for d in disks] != [3, 7] or any(d["compressed"] for d in disks):
                                raise ValueError(f"Missing disk measurements: {disks}")
                            if shutil.which("qemu-io"):
                                image = library / "test.qcow2"
                                subprocess.run(["qemu-io", "-f", "qcow2", "-c", "write -P 0 0 8M",
                                                "-c", "write -P 0x57 8M 64k", image],
                                               check=True, capture_output=True, timeout=15)
                                compact = {"id": 46, "method": "tools/call", "params": {
                                    "name": "compact_disk", "arguments": {"vm": names[0], "disk": "disk1"}}}
                                output = subprocess.check_output([program, "mcp"], cwd=home, env=env, timeout=20,
                                                                 input=(json.dumps(compact) + "\n").encode())
                                reply = json.loads(output)["result"]
                                report = json.loads(reply["content"][0]["text"]) if not reply["isError"] else {}
                                if (report.get("disk") != "disk1" or report.get("bytes_saved", 0) <= 0
                                        or report["bytes_before"] - report["bytes_after"] != report["bytes_saved"]):
                                    raise ValueError(f"Unexpected compaction result: {reply}")
                                subprocess.run(["qemu-io", "-f", "qcow2", "-c", "read -P 0 0 8M",
                                                "-c", "read -P 0x57 8M 64k", image],
                                               check=True, capture_output=True, timeout=15)
                        if details["isError"] or details["content"][1]["text"] != "\n".join(lines[-2:]):
                            raise ValueError("Incorrect settings log length")
                        result = subprocess.run([program, "mcp"], cwd=home, env=env, timeout=10, check=True,
                            input="".join(json.dumps(m)+"\n" for m in extra), capture_output=True, text=True)
                        log_path = library / "emupilot-workstation.log"
                        log_path.write_bytes(b"x"*9000000+b"\nshort\nlast")
                        tail = request_settings()
                        if tail["isError"] or tail["content"][1]["text"] != "short\nlast":
                            raise ValueError("Settings overread an unterminated log tail")
                        log_path.write_bytes(b"x"*8388609+b"\n"+("\r\n".join(lines)+"\r\n").encode())
                        (home / "hidden.ftvm").rename(other)
                        resources = [json.loads(line) for line in result.stdout.splitlines()]
                        templates, log, screen, invalid = resources
                        if result.stderr or len(templates["result"]["resourceTemplates"]) != 3:
                            raise ValueError("Missing MCP resource templates")
                        if log["result"]["contents"][0]["text"] != "\n".join(lines[-500:]):
                            raise ValueError("MCP log tail or line endings differ")
                        if "error" not in screen or "error" not in invalid:
                            raise ValueError("MCP returned an unavailable resource")
                        if reference:
                            data = subprocess.check_output([reference, "agent-inventory"], cwd=library, timeout=10,
                                input=json.dumps({"messages": extra, "agents": rules}).encode())
                            expected_resources = [json.loads(line) for line in data.splitlines()]
                            for a, b in zip(resources, expected_resources, strict=True):
                                if a != b:
                                    raise ValueError(f"MCP resource {a['id']} differs from Rust: {str(a)[:300]} vs {str(b)[:300]}")
                    if reference:
                        queries = messages + [{"id": 3, "method": "resources/list"}]
                        output = subprocess.check_output([reference, "agent-inventory"], cwd=library, timeout=10,
                            input=json.dumps({"messages": queries, "agents": rules}).encode())
                        originals = [json.loads(line) for line in output.splitlines()]
                        for actual, expected in zip(extra_answers, originals[first_extra:-1], strict=True):
                            if not actual["result"].get("isError", True):
                                for value in (actual, expected):
                                    item = value["result"]["content"][0]
                                    item["text"] = json.loads(item["text"])
                            if actual != expected:
                                raise ValueError(f"MCP tool response differs from Rust for request {actual['id']}")
                        if len(answers) == 3:
                            if enabled:
                                for entry in [answers[2], originals[2]]:
                                    obj = entry["result"]["contents"][0]
                                    obj["text"] = json.loads(obj["text"])
                            if answers[2] != originals[2]:
                                raise ValueError(f"MCP summary differs from Rust: {answers[2]} vs {originals[2]}")
                        original = [row["result"] for row in [originals[0], originals[1], originals[-1]]]
                        if original[0]["protocolVersion"] != hello["protocolVersion"] or original[0]["capabilities"] != hello["capabilities"]:
                            raise ValueError("MCP handshake differs from Rust")
                        if original[2]["resources"] != c["result"]["resources"]:
                            raise ValueError("MCP resource listing differs from Rust")
                        if enabled:
                            for result in [listing, original[1]]:
                                content = result["content"][0]
                                content["text"] = json.loads(content["text"])
                        if listing != original[1]:
                            raise ValueError(f"MCP inventory differs from Rust: {listing} vs {original[1]}")
                    stop.touch()
                    desktop.wait(timeout=30)
                    if desktop.returncode or path.exists():
                        raise ValueError("MCP socket was not released")
                finally:
                    if desktop.poll() is None:
                        desktop.terminate()


def check_window():
    check_disk_server(BUILD / "emupilot-blood")
    check_disk_server(BUILD / "emupilot-blood", structured=True)
    print("Blood packed disk reads, structured replies and allocation checks passed")
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        library = root / "library"
        library.mkdir()
        source = root / "profiles"
        source.mkdir()
        subprocess.run([BUILD / "blood-bench", "create"], cwd=source, check=True, timeout=30)
        reference = BUILD / "rust-bench"
        check_agents(BUILD / "emupilot-blood", source, reference if reference.is_file() else None)
        print("Blood agent socket, disabled access, denied machines and local inventory checks passed")
        preview = root / "window.png"

        env = os.environ.copy()
        env.pop("EMUPILOT_QEMU_BIN", None)

        def render(minimum=False, home="", scan=library, args=(), create=False):
            preview.unlink(missing_ok=True)
            subprocess.run([BUILD / "emupilot-blood", *args, "--headless-render", preview, "--frames", "3"],
                           cwd=root, env={**env, "EMUPILOT_BLOOD_LIBRARY": str(scan),
                                          "EMUPILOT_BLOOD_HOME": str(home),
                                          "EMUPILOT_BLOOD_CREATE": "1" if create else "0",
                                          "EMUPILOT_BLOOD_MINIMUM": "1" if minimum else "0"},
                           check=True, timeout=30)
            return preview.read_bytes()

        for minimum, width, height in [(False, 1180, 780), (True, 680, 460)]:
            render(minimum, create=True)
            check_geometry(preview, width, height, create=True)
        render(True)
        check_geometry(preview, 680, 460)
        empty = render()
        check_geometry(preview, 1180, 780)
        if sys.platform == "darwin":
            check_clipboard_conversion(preview)
            check_guest_clipboard(preview)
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

        home = root / "Blood Home"
        prefs = home / ".blood-preferences.json"
        production = home / ".preferences.json"
        render(home=home)
        initial = json.loads(prefs.read_text())
        local = str(selected.resolve())
        external = str(profile.resolve())
        defaults = dict(nat=dict(base="192.168.80.0", dhcp_first=128),
                        host_only=dict(base="192.168.81.0", dhcp_first=128), segments=[])
        agents = dict(enabled=True, operate="ask", hardware="ask", create="ask", delete="ask",
                      machines={}, folders=[], http={})
        if initial != dict(agents=agents, vm_folder=str(home.resolve()), library=[local], open_tabs=[], show_library=True, show_status_bar=True,
                           reopen_tabs=True, on_close="ask", networks=defaults,
                           stretch="keep-aspect", grab_on_motion=True, grab_on_click=True, grab_on_key=True):
            raise ValueError("Unexpected fresh workspace")
        production.write_bytes(b"production preferences must stay untouched")
        destination = root / 'VMs "雪"'
        destination.mkdir()
        untouched = destination / "outside.ftvm"
        original = (source / "Debian 64-bit.ftvm").read_bytes()
        untouched.write_bytes(original)
        initial.update(vm_folder=str(destination.resolve()), library=[external, local, str(root / "missing.ftvm")],
                       open_tabs=[external, local, external, str(root / "missing.ftvm")],
                       show_library=False, show_status_bar=False, on_close="run-in-background",
                       stretch="free", grab_on_motion=False, grab_on_click=False, grab_on_key=False,
                       networks=dict(nat=dict(base="172.31.3.0", dhcp_first=239),
                                     host_only=dict(base="10.0.1.0", dhcp_first=4), segments=["Lab, A", "Étage"]))
        prefs.write_text(json.dumps(initial))
        restored = render(home=home)
        expected = dict(initial, library=[local, external], open_tabs=[external, local])
        if json.loads(prefs.read_text()) != expected or render(home=home) != restored:
            raise ValueError("Workspace restart lost preferences, machine identity or tab order")
        prefs.write_text(json.dumps(dict(expected, reopen_tabs=False)))
        if render(home=home) == restored or json.loads(prefs.read_text()) != dict(expected, reopen_tabs=False, open_tabs=[]):
            raise ValueError("Disabling tab restoration did not take effect")
        if set(destination.iterdir()) != {untouched} or untouched.read_bytes() != original:
            raise ValueError("Changing the machine folder moved existing files or preferences")
        tools = root / 'QEMU "雪"'
        tools.mkdir()
        probe = tools / "qemu-img"
        probe.write_text('#!/bin/sh\n[ "$1" = "--version" ] || exit 1\necho "qemu-img version 9.2"\necho ok >> "$0.calls"\n')
        probe.chmod(0o700)
        env["EMUPILOT_QEMU_BIN"] = tools.name
        render(home=home)
        del env["EMUPILOT_QEMU_BIN"]
        render(home=home)
        if json.loads(prefs.read_text()).get("qemu_dir") != str(tools.resolve()):
            raise ValueError("QEMU folder was not restored")
        if (tools / "qemu-img.calls").read_text().splitlines() != ["ok", "ok"]:
            raise ValueError("QEMU discovery ignored the selected installation")
        for index, payload in enumerate([b"{", b'{"open_tabs":42}', b'{"vm_folder":"relative"}', b'{"qemu_dir":"relative"}']):
            prefs.write_bytes(payload)
            render(home=home)
            if json.loads(prefs.read_text())["agents"]["enabled"]:
                raise ValueError("Agent access was enabled after damaged preference recovery")
            suffix = f".{index}" if index else ""
            if (home / f"{prefs.name}.damaged{suffix}.json").read_bytes() != payload:
                raise ValueError("Damaged preferences were lost")
        if production.read_bytes() != b"production preferences must stay untouched":
            raise ValueError("Blood modified Rust preferences")
        prefs.unlink()
        prefs.symlink_to(production)
        render(home=home)
        if not prefs.is_symlink() or production.read_bytes() != b"production preferences must stay untouched":
            raise ValueError("Unreadable preferences should disable saving")

        default = root / "Default"
        deep = default / "group" / "nested"
        deep.mkdir(parents=True)
        visible = deep.parent / "visible.ftvm"
        visible.write_bytes(profile.read_bytes())
        (deep / "hidden.ftvm").write_bytes(selected.read_bytes())
        (default / "ignored.FTVM").write_bytes(selected.read_bytes())
        render(home=default, scan="")
        saved = default / ".blood-preferences.json"
        if json.loads(saved.read_text())["library"] != [str(visible.resolve())]:
            raise ValueError("Default library must match Rust depth and extension rules")
        render(home=default, scan="", args=[selected])
        active = json.loads(saved.read_text())
        if active["open_tabs"] != [local] or active["library"] != [str(visible.resolve()), local]:
            raise ValueError("Opening a configuration argument failed to persist its tab")

        # Opening the same VM at the same path isolates the device rows.
        config = json.loads(profile.read_bytes())
        config.update(drives=[dict(id="cd0", media=dict(kind="none"), connect_at_power_on=False)],
                      nics=[dict(id="net0", model="e1000", network=dict(kind="host-only"),
                                 mac="52:54:00:12:34:56", connect_at_power_on=False, forwards=[])])
        selected.write_text(json.dumps(config))
        no_media = render(scan="", args=[selected])
        config["drives"][0].update(media=dict(kind="image", path="/VMs/café.iso"), connect_at_power_on=True)
        selected.write_text(json.dumps(config))
        inserted = render(scan="", args=[selected])
        config["nics"][0]["connect_at_power_on"] = True
        selected.write_text(json.dumps(config))
        connected = render(scan="", args=[selected])
        if len({no_media, inserted, connected}) != 3 or render(scan="", args=[selected]) != connected:
            raise ValueError("Machine view failed to distinguish stable media and adapter states")


if __name__ == "__main__":
    check_control_fixture()
    check_window()
    print("Blood Home and Create geometry, library and restart checks passed")
