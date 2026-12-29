import contextlib
import io
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import diagnostics
import gaps
import toolchain


class Checks(unittest.TestCase):
    def test_target_drift_distinguishes_unmapped_and_overlapping_changes(self):
        output = io.StringIO()
        changed = {"crates/desktop/src/console.rs", "crates/machine/src/display/rfb.rs",
                   "crates/android/src/host.rs", "Cargo.toml", "README.md"}
        with (patch("gaps.paths", return_value=changed) as diff, patch("gaps.git", return_value="2"),
              contextlib.redirect_stdout(output)):
            gaps.target_changes("shared", "tip", {"crates/desktop/src/console.rs"})
        diff.assert_called_once_with("diff", "--name-only", "--no-renames", "-z", "shared", "tip", "--")
        text = output.getvalue()
        for expected in ("2 commits", "also changed on this branch", "rfb.blood", "keys.blood",
                         "no mapped Blood comparison", "Cargo.toml"):
            self.assertIn(expected, text)
        self.assertNotIn("README.md", text)

    def test_partial_checks_keep_unmapped_status(self):
        for path, (behavior, check) in gaps.PARTIAL_CHECKS.items():
            self.assertNotIn(path, gaps.PORTS)
            message = gaps.unmapped(path)
            self.assertIn("no mapped Blood comparison", message)
            self.assertIn(behavior, message)
            self.assertIn(check, message)
        with patch.object(Path, "is_file", return_value=False):
            self.assertNotIn("Recheck", gaps.unmapped("crates/desktop/src/tests.rs"))

    def test_gap_inventory_distinguishes_missing_partial_and_mapped(self):
        mapped = {"crates/machine/src/guest.rs"}
        partial = "crates/mcp/src/tools/machines.rs"
        missing = "crates/mcp/src/new.rs"
        paths = mapped | {partial, missing}
        with contextlib.redirect_stdout(io.StringIO()) as report:
            gaps.gap_inventory(paths, mapped)
        text = report.getvalue()
        self.assertIn("| `mcp` | 0 | 1 | 1 | 2 |", text)
        self.assertIn("| `machine` | 1 | 0 | 0 | 0 |", text)
        self.assertIn("experimental/check-window.py", text)
        self.assertEqual(text.count(missing), 1)
        self.assertEqual(text.count(partial), 1)
        with patch.object(Path, "is_file", return_value=False), contextlib.redirect_stdout(io.StringIO()) as report:
            gaps.gap_inventory(paths, mapped)
        self.assertIn("| `mcp` | 0 | 0 | 2 | 2 |", report.getvalue())

    def test_target_already_included(self):
        with patch("gaps.paths") as diff, contextlib.redirect_stdout(io.StringIO()) as output:
            gaps.target_changes("tip", "tip", set())
        diff.assert_not_called()
        self.assertIn("includes the target tip", output.getvalue())

    def test_desktop_account_order(self):
        # Exercise the Rust selector against synthetic guest data only.
        # compare.py also checks the exact script sent by Blood over QGA.
        source = (Path(__file__).resolve().parents[1] / "crates/core/src/transfer.rs").read_text()
        command = source.split('const FIND_DESKTOP: &str = r#"', 1)[1].split('"#;', 1)[0]
        command = command.replace("/etc/passwd", "./accounts").replace("/etc/shadow", "./states")
        command = command.replace("/root", "./admin")
        command = 'loginctl() { printf "%s\\n" "$1" "$session"; }\n' + command
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for home in ("locked", "active", "admin"):
                (root / home / "Desktop").mkdir(parents=True)
            (root / "states").write_text("locked:!:0\nactive::0\n")
            admin = "root:x:0:0::./admin:/bin/sh\n"
            people = "locked:x:1000:1000::./locked:/bin/sh\nactive:x:1001:1001::./active:/bin/sh\n"
            for accounts, session, chosen in [
                (admin + people, "", "active"),
                (admin + people, "1 1000 locked", "locked"),
                (admin, "", "admin"),
            ]:
                (root / "accounts").write_text(accounts)
                result = subprocess.run(["/bin/sh", "-c", command], cwd=root, check=True,
                                        env={"PATH": "/usr/bin:/bin", "session": session},
                                        capture_output=True, text=True, timeout=5)
                self.assertEqual((result.stdout, result.stderr), (f"./{chosen}/Desktop\n", ""))

    def test_advice_is_a_failure(self):
        report = dict(count=0, warnings=0, errors=0, advice=0, findings=[], dead={"dead_count": 0})
        self.assertTrue(diagnostics.clean("lint", report))
        for key in ("warnings", "advice", "errors", "count", "messages"):
            self.assertFalse(diagnostics.clean("lint", {**report, key: 1}))

    def test_warning_from_successful_build_script(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "src").mkdir()
            (root / "src/main.rs").write_text("fn main() {}")
            (root / "Cargo.toml").write_text('[workspace]\n[package]\nname="probe"\nversion="0.1.0"\nedition="2024"')
            (root / "build.rs").write_text('fn main() {println!("cargo::warning=diagnostic probe");}')
            result = subprocess.run(["python3", ".github/check-cargo.py", "build", "--offline",
                                     "--target-dir", root / "target", "--manifest-path", root / "Cargo.toml"],
                                    capture_output=True)
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn(b"diagnostic probe", result.stderr)
            self.assertTrue((root / "target/debug/probe").is_file())

    def test_passing_test_with_diagnostics(self):
        observation = dict(stop="Complete", budget_reached=False, stdout="", stderr="", detail="")
        report = dict(ok=True, picked=1, passed=1, executed=1, failed=0, omitted=0, refused=0, skipped=0,
                      refusals=[], choices=[dict(refusal="", observation=observation)])
        self.assertTrue(diagnostics.clean("test", report))
        for field in ("detail", "stdout", "stderr"):
            observation[field] = "warning"
            self.assertFalse(diagnostics.clean("test", report))
            observation[field] = ""

    def test_no_unrecognized_success(self):
        for out, err in [('{"ok":true}', ''), ('{"ok":true,"diagnostics":[]}', 'note'),
                         ('{"ok":true,"diagnostics":["warning"]}', ''), ('new format', '')]:
            with patch("diagnostics.subprocess.run", return_value=subprocess.CompletedProcess([], 0, out, err)):
                with self.assertRaises(SystemExit):
                    diagnostics.run("blood", "build")

    def test_cache_checks_latest_digest_each_time(self):
        import hashlib
        import json
        host = toolchain.HOSTS[toolchain.platform.system(), toolchain.platform.machine()]
        calls = []
        payload = b"first"

        def download(url, dest):
            calls.append(url)
            if url.endswith("/latest"):
                digest = hashlib.sha256(payload).hexdigest()
                asset = dict(name=f"blood-99.7.1-{host}.tar.gz", digest="sha256:" + digest)
                dest.write_text(json.dumps(dict(tag_name="v99.7.1", draft=False, prerelease=False, assets=[asset])))
            else:
                dest.write_bytes(payload)

        with tempfile.TemporaryDirectory() as directory, patch("toolchain.fetch", download):
            root = Path(directory)
            cache = root / "cache"
            _, archive, expected = toolchain.verified_archive(root, cache)
            archive.unlink()
            _, archive, _ = toolchain.verified_archive(root, cache)
            self.assertEqual(archive.read_bytes(), payload)
            self.assertEqual([url.endswith("/latest") for url in calls], [True, False, True])
            (cache / f"{expected}.tar.gz").write_bytes(b"damaged")
            toolchain.verified_archive(root, cache)
            self.assertEqual((cache / f"{expected}.tar.gz").read_bytes(), payload)
            payload = b"replacement"
            _, archive, _ = toolchain.verified_archive(root, cache)
            self.assertEqual(archive.read_bytes(), payload)
            self.assertEqual(len(calls), 7)
            with patch("toolchain.fetch", side_effect=OSError("unavailable")), self.assertRaises(OSError):
                toolchain.verified_archive(root, cache)

    def test_release_and_checksum(self):
        host = toolchain.HOSTS[toolchain.platform.system(), toolchain.platform.machine()]
        name = f"blood-99.7.1-{host}.tar.gz"
        import json
        release = dict(tag_name="v99.7.1", draft=False, prerelease=False,
                       assets=[dict(name=name, digest="sha256:" + "0" * 64)])
        self.assertEqual(toolchain.asset(release, host), ("v99.7.1", name, "0" * 64))

        def download(url, dest):
            dest.write_text(json.dumps(release) if url.endswith("/latest") else "damaged")

        with tempfile.TemporaryDirectory() as directory, patch("toolchain.fetch", download):
            with self.assertRaisesRegex(ValueError, "checksum mismatch"):
                toolchain.install(Path(directory))
        with self.assertRaises(ValueError):
            toolchain.asset({**release, "assets": []}, host)
