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
    def test_install_honors_changed_compiler_flags(self):
        makefile = Path(__file__).resolve().parents[1] / "Makefile"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.toml").write_text('version = "0.0.0"\n')
            cargo = root / "cargo"
            cargo.write_text('#!/bin/sh\n[ "$1" = build ] && [ "$2" = --locked ] || exit 1\n'
                             'mkdir -p target/release\nprintf "%s" "$RUSTFLAGS" > target/release/recast\n')
            cargo.chmod(0o755)
            for flags in ("-C opt-level=1", "-C opt-level=2"):
                subprocess.run(
                    ["make", "-f", str(makefile), "install", "PREFIX=installed", "CARGO=./cargo"],
                    cwd=root, env={**os.environ, "RUSTFLAGS": flags}, check=True, capture_output=True,
                )
                self.assertEqual((root / "installed/bin/recast").read_text(), flags)

    def test_normal_build_does_not_regenerate_shipped_tray_icon(self):
        makefile = Path(__file__).resolve().parents[1] / "Makefile"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.toml").write_text('version = "0.0.0"\n')
            icon = root / "assets/tray-icon.rgba"
            icon.parent.mkdir()
            icon.write_bytes(b"original")
            os.utime(icon, (1, 1))
            (icon.parent / "banner-logo.svg").touch()
            magick = root / "magick"
            magick.write_text('#!/bin/sh\nfor arg; do output=$arg; done\nprintf partial > "${output#RGBA:}"\nexit 1\n')
            magick.chmod(0o755)
            command = ["make", "-f", str(makefile)]
            options = dict(cwd=root, capture_output=True, text=True,
                           env={**os.environ, "PATH": f"{root}:{os.environ['PATH']}"})

            subprocess.run([*command, "build", "SRC=assets/tray-icon.rgba", "CARGO=true"],
                           check=True, **options)
            result = subprocess.run([*command, "tray-icon"], **options)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(icon.read_bytes(), b"original")
            self.assertEqual(list(icon.parent.glob(".recast-tray-icon.*")), [])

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

    def test_dist_preserves_existing_zip_until_success(self):
        makefile = Path(__file__).resolve().parents[1] / "Makefile"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.toml").write_text('version = "0.0.0"\n')
            archive = root / "target/bundle/ReCast.app.zip"
            archive.parent.mkdir(parents=True)
            archive.write_text("previous\n")
            ditto = root / "ditto"
            ditto.write_text('#!/bin/sh\nfor arg; do output=$arg; done\necho candidate > "$output"\n'
                             '[ "$FAIL_DITTO" = 0 ]\n')
            ditto.chmod(0o755)
            for fail, expected in ((1, "previous"), (0, "candidate")):
                with self.subTest(fail=fail):
                    result = subprocess.run(
                        ["make", "-f", str(makefile), "-o", "bundle", "dist"], cwd=root,
                        env={**os.environ, "PATH": f"{root}:{os.environ['PATH']}", "FAIL_DITTO": str(fail)},
                        capture_output=True, text=True,
                    )
                    self.assertEqual(result.returncode == 0, fail == 0, result.stderr)
                    self.assertEqual(archive.read_text().strip(), expected)
                    self.assertEqual(list(archive.parent.iterdir()), [archive])

    def test_notarize_preserves_existing_zip_until_success(self):
        makefile = Path(__file__).resolve().parents[1] / "Makefile"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shutil.copyfile(makefile, root / "Makefile")
            (root / "Cargo.toml").write_text('version = "0.0.0"\n')
            for path in ("target/release/recast", "assets/recast.icns", "LICENSE", "licenses/test.txt", "licenses/test.tsv"):
                fixture = root / path
                fixture.parent.mkdir(parents=True, exist_ok=True)
                fixture.touch()
            archive = root / "target/bundle/ReCast.app.zip"
            archive.parent.mkdir()
            commands = {
                "codesign": "true",
                "ditto": 'for argument; do output=$argument; done\n'
                         'if [ -e stapled ]; then echo stapled; else echo unsigned; fi > "$output"',
                "xcrun": 'if [ "$1" = notarytool ] && [ "$FAIL_NOTARY" = 1 ]; then exit 1; fi\n'
                         'if [ "$1 $2" = "stapler staple" ]; then touch stapled; fi',
            }
            for command, body in commands.items():
                stub = root / command
                stub.write_text(f"#!/bin/sh\n{body}\n")
                stub.chmod(0o755)
            for identity, fail_notary, expected in (("-", False, "previous"), ("Test ID", True, "previous"), ("Test ID", False, "stapled")):
                with self.subTest(identity=identity, fail_notary=fail_notary):
                    archive.write_text("previous\n")
                    result = subprocess.run(
                        ["make", "notarize", "SRC=", f"CODESIGN_ID={identity}"], cwd=root,
                        env={**os.environ, "PATH": f"{root}:{os.environ['PATH']}", "FAIL_NOTARY": str(int(fail_notary))},
                        capture_output=True, text=True,
                    )
                    self.assertEqual(result.returncode == 0, expected == "stapled", result.stderr)
                    self.assertEqual(archive.read_text().strip(), expected)
                    self.assertEqual(list(archive.parent.glob(".recast-notary.*")), [])

            archive.unlink()
            archive.mkdir()
            result = subprocess.run(
                ["make", "notarize", "SRC=", "CODESIGN_ID=Test ID"], cwd=root,
                env={**os.environ, "PATH": f"{root}:{os.environ['PATH']}", "FAIL_NOTARY": "0"},
                capture_output=True, text=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Cannot replace directory", result.stderr)
            self.assertEqual(list(archive.iterdir()), [])

    def test_service_paths_survive_spaces_and_special_characters(self):
        makefile = Path(__file__).resolve().parents[1] / "Makefile"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            shutil.copyfile(makefile, root / "Makefile")
            (root / "Cargo.toml").write_text('version = "0.0.0"\n')
            binary = root / "target/release/recast"
            binary.parent.mkdir(parents=True)
            binary.write_text("test binary")
            for tool in ("systemctl", "launchctl"):
                stub = root / tool
                stub.write_text(f"#!/bin/sh\nprintf '%s\\n' \"$*\" >> {tool}.log\n")
                stub.chmod(0o755)
            id_tool = root / "id"
            id_tool.write_text("#!/bin/sh\nif [ \"$1\" = -u ]; then echo 501; else echo input; fi\n")
            id_tool.chmod(0o755)
            prefix = root / "Tools & <Games> 100%"
            user_home = root / "Home & <Test>"
            custom_config = root / "settings dir"
            relative_config = "relative settings /nested"
            plist = user_home / "Library/LaunchAgents/org.recast.plist"
            unit = custom_config / "systemd/user/recast.service"
            for registration in (plist, unit):
                previous = root / f"previous-{registration.name}"
                previous.write_text("previous registration")
                registration.parent.mkdir(parents=True)
                registration.symlink_to(previous)
            for target, config in (("service-macos", custom_config), ("service-linux", custom_config),
                                   ("service-linux", relative_config)):
                subprocess.run(
                    ["make", target,
                     "SRC=", f"PREFIX={prefix}", f"HOME={user_home}", f"XDG_CONFIG_HOME={config}"],
                    cwd=root, env={**os.environ, "PATH": str(root) + ":" + os.environ["PATH"]},
                    capture_output=True, text=True, check=True,
                )
            for registration in (plist, unit):
                self.assertFalse(registration.is_symlink())
                self.assertEqual((root / f"previous-{registration.name}").read_text(), "previous registration")
                self.assertEqual(list(registration.parent.iterdir()), [registration])
            installed = str(prefix / "bin/recast")
            launch_agent = plistlib.loads(plist.read_bytes())
            self.assertEqual(launch_agent["ProgramArguments"], [installed])
            logs = user_home / "Library/Logs/ReCast"
            self.assertTrue(logs.is_dir())
            self.assertEqual(launch_agent["StandardOutPath"], str(logs / "recast.out.log"))
            self.assertEqual(launch_agent["StandardErrorPath"], str(logs / "recast.err.log"))
            unit_lines = unit.read_text().splitlines()
            default_unit = user_home / ".config/systemd/user/recast.service"
            self.assertTrue(default_unit.is_file())
            self.assertEqual(default_unit.read_bytes(), unit.read_bytes())
            self.assertFalse((root / relative_config).exists())
            self.assertIn(f'ExecStart="{installed.replace("%", "%%")}"', unit_lines)
            self.assertIn("After=graphical-session-pre.target", unit_lines)
            self.assertIn("PartOf=graphical-session.target", unit_lines)
            self.assertIn("WantedBy=graphical-session.target", unit_lines)
            self.assertNotIn("After=graphical-session.target", unit_lines)
            self.assertEqual(
                (root / "systemctl.log").read_text().splitlines(),
                ["--user daemon-reload", "--user enable recast.service", "--user restart recast.service"] * 2,
            )

    def test_linux_service_uninstall_keeps_unit_until_stop_and_disable_succeed(self):
        makefile = Path(__file__).resolve().parents[1] / "Makefile"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.toml").write_text('version = "0.0.0"\n')
            unit = root / "systemd/user/recast.service"
            unit.parent.mkdir(parents=True)
            unit.write_text("previous unit\n")
            systemctl = root / "systemctl"
            systemctl.write_text('#!/bin/sh\necho "$2" >> systemctl.log\n'
                                 '[ "$3" != --now ] && [ "$2" != "$FAIL_SYSTEMCTL" ]\n')
            systemctl.chmod(0o755)
            log = root / "systemctl.log"
            for failure, commands in (("stop", ["stop"]), ("disable", ["stop", "disable"]),
                                      ("", ["stop", "disable", "daemon-reload"]), ("", [])):
                with self.subTest(failure=failure, commands=commands):
                    log.unlink(missing_ok=True)
                    result = subprocess.run(
                        ["make", "-f", str(makefile), "service-uninstall-linux", f"XDG_CONFIG_HOME={root}"],
                        cwd=root, env={**os.environ, "PATH": f"{root}:{os.environ['PATH']}",
                                       "FAIL_SYSTEMCTL": failure}, capture_output=True, text=True,
                    )
                    self.assertEqual(result.returncode == 0, not failure, result.stderr)
                    self.assertEqual(unit.exists(), bool(failure))
                    self.assertEqual(log.read_text().splitlines() if log.exists() else [], commands)

    def test_macos_service_install_reports_failed_launchd_operations(self):
        makefile = Path(__file__).resolve().parents[1] / "Makefile"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.toml").write_text('version = "0.0.0"\n')
            binary = root / "target/release/recast"
            binary.parent.mkdir(parents=True)
            binary.touch()
            launchctl = root / "launchctl"
            launchctl.write_text('#!/bin/sh\nprintf "%s\\n" "$*" >> launchctl.log\n'
                                 'if [ "$1" = print ]; then exit "$PRINT_STATUS"; fi\n'
                                 'if [ "$1" = bootstrap ] && grep -q "^previous registration$" "$3"; then\n'
                                 '  [ "$FAIL_LAUNCHCTL" != restore ]; exit $?\n'
                                 'fi\n'
                                 'if [ "$1" = bootstrap ]; then\n'
                                 '  case "$FAIL_LAUNCHCTL" in restore|restore-file|no-plist|first-install) exit 1;; esac\n'
                                 'fi\n'
                                 '[ "$1" != "$FAIL_LAUNCHCTL" ]\n')
            launchctl.chmod(0o755)
            move = root / "mv"
            move.write_text('#!/bin/sh\nif [ "$FAIL_LAUNCHCTL" = restore-file ] && '
                            '[ "${2##*/}" = previous.plist ]; then exit 1; fi\n'
                            'exec /bin/mv "$@"\n')
            move.chmod(0o755)
            log = root / "launchctl.log"
            uid = os.getuid()
            plist = root / "Library/LaunchAgents/org.recast.plist"
            for print_status, failure, success, commands in (
                (0, "directory", False, []),
                (0, "bootout", False, ["print", "bootout"]),
                (0, "enable", False, ["print", "bootout", "enable", "bootstrap"]),
                (0, "bootstrap", False, ["print", "bootout", "enable", "bootstrap", "bootstrap"]),
                (0, "restore", False, ["print", "bootout", "enable", "bootstrap", "bootstrap"]),
                (0, "restore-file", False, ["print", "bootout", "enable", "bootstrap"]),
                (0, "no-plist", False, ["print", "bootout", "enable", "bootstrap"]),
                (113, "bootstrap", False, ["print", "enable", "bootstrap"]),
                (113, "first-install", False, ["print", "enable", "bootstrap"]),
                (1, "", False, ["print"]),
                (112, "", False, ["print"]),
                (113, "", True, ["print", "enable", "bootstrap"]),
                (0, "", True, ["print", "bootout", "enable", "bootstrap"]),
            ):
                with self.subTest(print_status=print_status, failure=failure):
                    log.unlink(missing_ok=True)
                    plist.parent.mkdir(parents=True, exist_ok=True)
                    if failure == "directory":
                        plist.mkdir()
                    elif failure in ("no-plist", "first-install"):
                        plist.unlink(missing_ok=True)
                    else:
                        plist.write_text("previous registration")
                    result = subprocess.run(
                        ["make", "-f", str(makefile), "service-macos", "SRC=", f"HOME={root}"],
                        cwd=root, env={**os.environ, "PATH": f"{root}:{os.environ['PATH']}",
                                       "PRINT_STATUS": str(print_status),
                                       "FAIL_LAUNCHCTL": failure},
                        capture_output=True, text=True,
                    )
                    self.assertEqual(result.returncode == 0, success, result.stderr)
                    if failure == "restore-file":
                        backups = list(plist.parent.glob(".recast-agent.*/previous.plist"))
                        self.assertEqual(len(backups), 1)
                        self.assertEqual(backups[0].read_text(), "previous registration")
                        self.assertIn(str(backups[0]), result.stderr)
                        shutil.rmtree(backups[0].parent)
                    elif failure in ("no-plist", "first-install"):
                        self.assertFalse(plist.exists())
                    elif failure == "directory":
                        plist.rmdir()
                    elif not success:
                        self.assertEqual(plist.read_text(), "previous registration")
                    self.assertEqual(list(plist.parent.glob(".recast-agent.*")), [])
                    if failure in ("restore", "no-plist"):
                        self.assertIn("Could not restart the previous LaunchAgent", result.stderr)
                    if print_status in (1, 112):
                        self.assertIn(f"Could not inspect LaunchAgent gui/{uid}/org.recast", result.stderr)
                    self.assertEqual(
                        log.read_text().splitlines() if log.exists() else [],
                        [f"{action} gui/{uid} {plist}" if action == "bootstrap"
                         else f"{action} gui/{uid}/org.recast" for action in commands],
                    )
                    self.assertEqual("LaunchAgent installed" in result.stdout, success)

    def test_macos_service_uninstall_keeps_plist_when_launchd_fails(self):
        makefile = Path(__file__).resolve().parents[1] / "Makefile"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.toml").write_text('version = "0.0.0"\n')
            plist = root / "Library/LaunchAgents/org.recast.plist"
            plist.parent.mkdir(parents=True)
            launchctl = root / "launchctl"
            launchctl.write_text('#!/bin/sh\nprintf "%s\\n" "$*" >> launchctl.log\n'
                                 'case "$1" in\n'
                                 '  print) exit "$PRINT_STATUS" ;;\n'
                                 '  bootout) exit "$BOOTOUT_STATUS" ;;\n'
                                 'esac\n')
            launchctl.chmod(0o755)
            log = root / "launchctl.log"
            service = f"gui/{os.getuid()}/org.recast"
            for print_status, bootout_status, success in [(0, 5, False), (1, 0, False),
                                                          (112, 0, True), (113, 0, True), (0, 0, True)]:
                with self.subTest(print_status=print_status, bootout_status=bootout_status):
                    log.unlink(missing_ok=True)
                    plist.write_text("previous registration")
                    result = subprocess.run(
                        ["make", "-f", str(makefile), "service-uninstall-macos", f"HOME={root}"],
                        cwd=root, env={**os.environ, "PATH": f"{root}:{os.environ['PATH']}",
                                       "PRINT_STATUS": str(print_status), "BOOTOUT_STATUS": str(bootout_status)},
                        capture_output=True, text=True,
                    )
                    self.assertEqual(result.returncode == 0, success, result.stderr)
                    self.assertEqual(plist.exists(), not success)
                    self.assertEqual("LaunchAgent stopped and removed" in result.stdout, success)
                    commands = [f"print {service}"]
                    if print_status == 0:
                        commands.append(f"bootout {service}")
                    self.assertEqual(log.read_text().splitlines(), commands)

    def test_parallel_service_failure_does_not_change_group_membership(self):
        makefile = Path(__file__).resolve().parents[1] / "Makefile"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shutil.copyfile(makefile, root / "Makefile")
            (root / "Cargo.toml").write_text('version = "0.0.0"\n')
            for name, body in {"cargo": "sleep 1; exit 1", "id": "[ \"$1\" = -un ] && echo fixture-user || echo video",
                               "sudo": "touch input-group-modified"}.items():
                stub = root / name
                stub.write_text(f"#!/bin/sh\n{body}\n")
                stub.chmod(0o755)
            result = subprocess.run(
                ["make", "-j2", "service-linux", "SRC=Cargo.toml", "PREFIX=installed"],
                cwd=root, env={**os.environ, "PATH": f"{root}:{os.environ['PATH']}"},
                capture_output=True, text=True, timeout=5,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse((root / "input-group-modified").exists())

    def test_input_group_setup_checks_exact_group_for_current_account(self):
        makefile = Path(__file__).resolve().parents[1] / "Makefile"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.toml").write_text('version = "0.0.0"\n')
            for name, body in {
                "id": '[ "$1" = -un ] && echo fixture-user || echo "$FIXTURE_GROUPS"',
                "sudo": 'printf "%s\\n" "$@" > sudo.args',
            }.items():
                stub = root / name
                stub.write_text(f"#!/bin/sh\n{body}\n")
                stub.chmod(0o755)
            sudo_args = root / "sudo.args"
            for groups, expected in (("video-input audio", "usermod\n-aG\ninput\n--\nfixture-user\n"),
                                     ("video input audio", None)):
                with self.subTest(groups=groups):
                    sudo_args.unlink(missing_ok=True)
                    subprocess.run(
                        ["make", "-f", str(makefile), "setup-input-group"], cwd=root,
                        env={**os.environ, "PATH": f"{root}:{os.environ['PATH']}",
                             "USER": "stale-user", "FIXTURE_GROUPS": groups},
                        capture_output=True, text=True, check=True,
                    )
                    self.assertEqual(sudo_args.read_text() if sudo_args.exists() else None, expected)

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
