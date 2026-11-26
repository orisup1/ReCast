import os
from pathlib import Path
import shlex
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "src/platform/deploy-macos.sh"


class MacDeployTest(unittest.TestCase):
    def test_app_upgrade_keeps_previous_bundle_on_failure(self):
        for failure in ("ditto", "codesign", "running", "mv", ""):
            with self.subTest(failure=failure), tempfile.TemporaryDirectory() as temp:
                root = Path(temp)
                install_dir = root / "Applications [Test]+"
                existing_app = install_dir / "ReCast.app"
                existing_app.mkdir(parents=True)
                (existing_app / "old").touch()

                source = root / "target/bundle/ReCast.app/Contents/MacOS/recast"
                source.parent.mkdir(parents=True)
                source.touch(mode=0o755)
                script = root / "src/platform/deploy-macos.sh"
                script.parent.mkdir(parents=True)
                script.write_text(SCRIPT.read_text().replace(
                    'INSTALL_DIR="/Applications"', f"INSTALL_DIR={shlex.quote(str(install_dir))}"
                ))

                bin_dir = root / "bin"
                bin_dir.mkdir()
                commands = {
                    "uname": "echo Darwin",
                    "make": "true",
                    "lsof": 'for arg; do path=$arg; done\n'
                            '[ "$path" = "$DEST_BUNDLE/Contents/MacOS/recast" ] || exit 1\n'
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
                    stub = bin_dir / command
                    stub.write_text(f"#!/bin/sh\n{body}\n")
                    stub.chmod(0o755)

                result = subprocess.run(
                    ["bash", script],
                    env={**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}",
                         "FAILURE": failure, "DEST_BUNDLE": str(existing_app)},
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(result.returncode, bool(failure), result.stderr)
                self.assertEqual((existing_app / "old").exists(), bool(failure))
                self.assertEqual(
                    (existing_app / "Contents/MacOS/recast").exists(), not failure
                )
                self.assertEqual(list(install_dir.iterdir()), [existing_app])
