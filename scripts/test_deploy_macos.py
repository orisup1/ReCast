import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "src/platform/deploy-macos.sh"


class MacDeployTest(unittest.TestCase):
    def test_app_upgrade_keeps_previous_bundle_on_failure(self):
        for failure in ("ditto", "codesign", "running", "lsof-missing", "lsof-error", "mv", ""):
            with self.subTest(failure=failure), tempfile.TemporaryDirectory() as temp:
                root = Path(temp).resolve()
                install_dir = root / "Applications [Test]+"
                existing_app = install_dir / "ReCast.app"
                existing_executable = existing_app / "Contents/MacOS/recast"
                existing_executable.parent.mkdir(parents=True)
                existing_executable.write_bytes(b"previous")
                existing_executable.chmod(0o755)
                (existing_app / "old").touch()

                source = root / "target/bundle/ReCast.app/Contents/MacOS/recast"
                source.parent.mkdir(parents=True)
                source.write_bytes(b"candidate")
                source.chmod(0o755)
                script = root / "src/platform/deploy-macos.sh"
                script.parent.mkdir(parents=True)
                script.write_text(SCRIPT.read_text().replace(
                    'INSTALL_DIR="/Applications"', f"INSTALL_DIR={shlex.quote(str(install_dir))}"
                ))

                bin_dir = root / "bin"
                bin_dir.mkdir()
                for command in ("bash", "dirname", "mktemp", "cp", "rm"):
                    (bin_dir / command).symlink_to(shutil.which(command))
                commands = {
                    "uname": "echo Darwin",
                    "make": '[ "$1" = -C ] && [ "$2" = "$EXPECTED_REPO_ROOT" ]',
                    "lsof": 'for arg; do path=$arg; done\n'
                            '[ "$path" = "$DEST_BUNDLE/Contents/MacOS/recast" ] || exit 1\n'
                            'if [ "$FAILURE" = lsof-error ]; then\n'
                            '  echo "lsof: could not inspect executable" >&2; exit 1\n'
                            'fi\n'
                            '[ "$FAILURE" = running ] && [ "$5" = -- ] && echo 2147483647',
                    "osascript": "false",
                    "sleep": "true",
                    "ditto": '[ "$FAILURE" != ditto ] && cp -R "$1" "$2"',
                    "xattr": "true",
                    "codesign": '[ "$FAILURE" != codesign ]',
                    "mv": 'if [ "$FAILURE" = mv ] && [ "$2" = "$DEST_BUNDLE" ] && '
                          '[ "${1##*/}" = ReCast.app ]; then exit 1; fi\n'
                          'exec /bin/mv "$@"',
                    "tccutil": "true",
                }
                for command, body in commands.items():
                    if failure == "lsof-missing" and command == "lsof":
                        continue
                    stub = bin_dir / command
                    stub.write_text(f"#!/bin/sh\n{body}\n")
                    stub.chmod(0o755)

                result = subprocess.run(
                    ["bash", script.relative_to(root)], cwd=root,
                    env={**os.environ, "PATH": str(bin_dir), "CDPATH": ".",
                         "FAILURE": failure, "DEST_BUNDLE": str(existing_app),
                         "EXPECTED_REPO_ROOT": str(root)},
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(result.returncode, bool(failure), result.stderr)
                if failure == "lsof-error":
                    self.assertIn("lsof: could not inspect executable", result.stderr)
                self.assertEqual((existing_app / "old").exists(), bool(failure))
                self.assertEqual(
                    existing_executable.read_bytes(), b"previous" if failure else b"candidate"
                )
                self.assertEqual(list(install_dir.iterdir()), [existing_app])
