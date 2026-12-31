"""Exercise six concurrent Windows stdio relays against one disposable workstation."""
import json
import os
import shutil
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path


def exchange(client, seq):
    request = {"jsonrpc": "2.0", "id": seq, "method": "initialize" if seq == 0 else "ping"}
    client.stdin.write(json.dumps(request) + "\n")
    client.stdin.flush()
    answer = json.loads(client.stdout.readline())
    if answer.get("id") != seq or "result" not in answer:
        raise ValueError(f"Unexpected MCP response for request {seq}")


def exercise(exe, folder):
    # A unique copy lets cleanup identify the detached owner without relying on
    # parent PIDs or touching another installation on the same Windows account.
    exe = Path(shutil.copy2(exe, folder))
    env = dict(os.environ, EMUPILOT_DATA=str(folder), EP_TEST_EXE=str(exe))
    clients = []
    owners = """
        $ErrorActionPreference = 'Stop'
        $owners = @(Get-Process -Name 'emupilot-workstation' -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -eq $env:EP_TEST_EXE })
    """
    try:
        for _ in range(6):
            clients.append(subprocess.Popen([exe, "mcp"], env=env, stdin=subprocess.PIPE,
                                            stdout=subprocess.PIPE, text=True, encoding="utf-8"))
        with ThreadPoolExecutor(max_workers=6) as pool:
            for seq in range(10):
                futures = [pool.submit(exchange, client, seq) for client in clients]
                try:
                    for future in futures:
                        future.result(timeout=45 if seq == 0 else 10)
                except BaseException:
                    for client in clients:
                        if client.poll() is None:
                            client.kill()
                    raise
        subprocess.run(["pwsh", "-NoProfile", "-File", ".github/host-processes.ps1", "-VerifySixClients",
                        "-TestExecutable", str(exe)],
                       check=True, timeout=30)
        for client in clients:
            client.stdin.close()
        for client in clients:
            if client.wait(timeout=10) != 0:
                raise RuntimeError("A relay failed to exit cleanly")
        subprocess.run(["pwsh", "-NoProfile", "-Command", owners + """
            if ($owners.Count -ne 1) { throw 'Expected one workstation after disconnect' }
        """], env=env, check=True, timeout=30)
    finally:
        for process in clients:
            if process.poll() is None:
                process.kill()
            process.wait(timeout=10)
            for stream in (process.stdin, process.stdout):
                if stream:
                    stream.close()
        subprocess.run(["pwsh", "-NoProfile", "-Command", owners + """
            foreach ($owner in $owners) {
                $owner.Kill()
                if (!$owner.WaitForExit(10000)) { throw 'Test owner failed to exit' }
            }
        """], env=env, check=True, timeout=30)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as root:
        exercise(Path(sys.argv[1]).resolve(), Path(root))
