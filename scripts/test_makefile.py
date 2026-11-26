"""Exercise build ordering without compiling or cleaning the real workspace."""

from pathlib import Path
import os
import plistlib
import shutil
import subprocess
import sys
import tempfile
import unittest


@unittest.skipUnless(shutil.which("make"), "make is not installed")
class BuildOrderingTests(unittest.TestCase):
    def test_install_keeps_previous_binary_if_copy_fails(self):
        makefile = Path(__file__).resolve().parents[1] / "Makefile"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.toml").write_text('version = "0.0.0"\n')
            binary = root / "target/release/recast"
            binary.parent.mkdir(parents=True)
            binary.write_text("candidate binary\n")
            installed = root / "installed/bin/recast"
            installed.parent.mkdir(parents=True)
            installed.write_text("working binary\n")
            fail_copy = root / "fail-copy"
            fail_copy.write_text('#!/bin/sh\nprintf "partial" > "$4"\nexit 1\n')
            fail_copy.chmod(0o755)

            result = subprocess.run(
                ["make", "-f", str(makefile), "install", "SRC=", "PREFIX=installed", "INSTALL=./fail-copy"],
                cwd=root, capture_output=True, text=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(installed.read_text(), "working binary\n")
            self.assertEqual(list(installed.parent.iterdir()), [installed])

    def test_service_paths_survive_spaces_and_special_characters(self):
        makefile = Path(__file__).resolve().parents[1] / "Makefile"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            (root / "Cargo.toml").write_text('version = "0.0.0"\n')
            binary = root / "target/release/recast"
            binary.parent.mkdir(parents=True)
            binary.write_text("test binary")
            for tool in ("systemctl", "launchctl"):
                stub = root / tool
                stub.write_text(f"#!/bin/sh\nprintf '%s\\n' \"$*\" >> {tool}.log\n")
                stub.chmod(0o755)
            prefix = root / "Tools & <Games> 100%"
            for target in ("service-macos", "service-linux"):
                subprocess.run(
                    ["make", "-f", str(makefile), "-o", "setup-input-group", target,
                     "SRC=", f"PREFIX={prefix}", f"HOME={root}/test home", f"XDG_CONFIG_HOME={root}/settings dir"],
                    cwd=root, env={**os.environ, "PATH": str(root) + ":" + os.environ["PATH"]},
                    capture_output=True, text=True, check=True,
                )
            installed = str(prefix / "bin/recast")
            plist = root / "test home/Library/LaunchAgents/org.recast.plist"
            self.assertEqual(plistlib.loads(plist.read_bytes())["ProgramArguments"], [installed])
            unit = root / "settings dir/systemd/user/recast.service"
            unit_lines = unit.read_text().splitlines()
            self.assertIn(f'ExecStart="{installed.replace("%", "%%")}"', unit_lines)
            self.assertIn("After=graphical-session-pre.target", unit_lines)
            self.assertIn("PartOf=graphical-session.target", unit_lines)
            self.assertIn("WantedBy=graphical-session.target", unit_lines)
            self.assertNotIn("After=graphical-session.target", unit_lines)
            self.assertEqual(
                (root / "systemctl.log").read_text().splitlines(),
                ["--user daemon-reload", "--user enable recast.service", "--user restart recast.service"],
            )

    def test_parallel_rebuild_and_deploy_use_a_fresh_binary(self):
        makefile = Path(__file__).resolve().parents[1] / "Makefile"
        for target in ("rebuild", "deploy"):
            with self.subTest(target=target), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                shutil.copyfile(makefile, root / "Makefile")
                (root / "Cargo.toml").write_text('version = "0.0.0"\n')
                binary = root / "target/release/recast"
                binary.parent.mkdir(parents=True)
                binary.write_text("old binary\n")
                candidate = root / "target/release-candidate/recastMac"
                candidate.parent.mkdir()
                candidate.write_text("packaged binary\n")
                (root / "cargo.py").write_text('''\
from pathlib import Path
import os
import shutil
import sys
import time

target_dir = Path(os.environ["CARGO_TARGET_DIR"])
if "--target-dir" in sys.argv:
    target_dir = Path(sys.argv[sys.argv.index("--target-dir") + 1])
if sys.argv[1] == "clean":
    time.sleep(0.1)
    clean_dir = target_dir / "release" if "--release" in sys.argv else target_dir
    shutil.rmtree(clean_dir, ignore_errors=True)
else:
    path = target_dir / "release/recast"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("fresh binary\\n")
''')
                result = subprocess.run(
                    ["make", "-j4", target, "SRC=Cargo.toml",
                     f"CARGO={sys.executable} cargo.py", "PREFIX=installed"],
                    cwd=root, env={**os.environ, "CARGO_TARGET_DIR": "other-target"},
                    capture_output=True, text=True, timeout=10,
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertTrue(binary.exists(), result.stdout + result.stderr)
                self.assertEqual(binary.read_text(), "fresh binary\n")
                self.assertEqual(candidate.read_text(), "packaged binary\n")
                if target == "deploy":
                    self.assertEqual((root / "installed/bin/recast").read_text(), "fresh binary\n")


if __name__ == "__main__":
    unittest.main()
